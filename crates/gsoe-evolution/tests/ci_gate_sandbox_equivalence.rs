//! ci_gate 沙箱出口 —— 集成测试面(只断言**无需 crate 内部 API** 的部分)。
//!
//! W-V8 P6 SubTask 6.2(R1 裁决 C.1)。需要内部 API 的断言(判定等价性 / 策略拒绝 /
//! 退化守卫 / test-only 构造器 / 显式 env)在本 crate 的
//! `src/ci_gate/sandbox_exit.rs` 的 `#[cfg(test)] mod tests` 内。
//!
//! 本文件锁三件事:
//! 1. **单一出口结构锁**:`ci_gate` 模块内裸 `Command::new` 直接调用点 = 0
//!    (`Command::new` 只允许出现在 `sandbox_exit.rs`);
//! 2. **策略不降级硬锁**:出口策略的 `blocked_patterns` 与 `default_secure()` 逐条相等;
//! 3. **allowlist 精确内容**:= 基线 18 项 ∪ 4 个生产 program = 22 项。
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use gsoe_evolution::ci_gate::ci_gate_sandbox_policy;
use seccore::policy::CommandPolicy;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// `default_secure()` 的 `blocked_patterns` 条数(L0 语义冻结迁移,见 ADR-054 决策 3)。
const EXPECTED_BLOCKED_PATTERN_COUNT: usize = 20;
/// `default_secure()` 的只读命令白名单条数。
const EXPECTED_BASELINE_ALLOWLIST_COUNT: usize = 18;
/// 本波次显式放行的生产 program(仅 ci_gate 生产 5 点所需)。
const PRODUCTION_PROGRAMS: [&str; 4] = ["cargo", "git", "taskkill", "kill"];
/// 绝不允许进入白名单的 program(与 L0 `command_validation.rs` 的安全决策一致)。
const FORBIDDEN_PROGRAMS: [&str; 4] = ["powershell.exe", "sh", "tasklist", "curl"];
/// `ci_gate` 模块必须存在的源文件(防「目录读不到 ⇒ 扫描 0 文件 ⇒ 假绿」)。
const EXPECTED_CI_GATE_FILES: [&str; 8] = [
    "ci_gate.rs",
    "cargo.rs",
    "gate.rs",
    "inv9.rs",
    "materialize.rs",
    "mock.rs",
    "sandbox_exit.rs",
    "supervise.rs",
];

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string()
}

/// 收集 `ci_gate` 模块根(`src/ci_gate.rs`)与全部子模块文件(`src/ci_gate/*.rs`)。
fn ci_gate_sources() -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let mut files = vec![src_dir().join("ci_gate.rs")];
    for entry in std::fs::read_dir(src_dir().join("ci_gate"))? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// 非注释行中 `Command::new(` 的出现次数。
///
/// WHY 排除注释行:doc 注释里的 `Command::new` 是文档引用而非调用点,
/// 计入会让锁在「实现正确但注释提到旧写法」时假红。
fn bare_command_new_sites(source: &str) -> usize {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .filter(|line| line.contains("Command::new("))
        .count()
}

/// ① 单一出口结构锁:`ci_gate` 内裸 `Command::new` 直接调用点 = 0。
#[test]
fn ci_gate_has_no_bare_command_new_outside_sandbox_exit() -> TestResult {
    let files = ci_gate_sources()?;
    let names: BTreeSet<String> = files.iter().map(|path| file_name_of(path)).collect();
    for expected in EXPECTED_CI_GATE_FILES {
        assert!(
            names.contains(expected),
            "扫描前提被破坏: ci_gate 模块缺少 {expected}(已扫描: {names:?})"
        );
    }

    let mut offenders: Vec<String> = Vec::new();
    for path in &files {
        let name = file_name_of(path);
        if name == "sandbox_exit.rs" {
            continue;
        }
        let source = std::fs::read_to_string(path)?;
        let sites = bare_command_new_sites(&source);
        if sites > 0 {
            offenders.push(format!("{name}: {sites} 处裸 Command::new"));
        }
    }
    assert!(
        offenders.is_empty(),
        "ci_gate 内裸 Command::new 直接调用点必须为 0(只允许 sandbox_exit.rs): {offenders:?}"
    );

    // 反假绿:唯一出口文件自身必须真的持有 Command::new,否则本锁等于没扫到任何东西。
    let exit_source = std::fs::read_to_string(src_dir().join("ci_gate").join("sandbox_exit.rs"))?;
    assert!(
        bare_command_new_sites(&exit_source) > 0,
        "sandbox_exit.rs 必须持有 Command::new;若为 0 说明扫描口径失效或出口已消失"
    );
    Ok(())
}

/// ② 策略不降级硬锁:出口策略的 `blocked_patterns` 与 `default_secure()` 逐条相等。
#[test]
fn exit_policy_keeps_every_default_blocked_pattern() -> TestResult {
    let exit_policy = ci_gate_sandbox_policy();
    let baseline = CommandPolicy::default_secure();

    assert_eq!(
        baseline.blocked_patterns.len(),
        EXPECTED_BLOCKED_PATTERN_COUNT,
        "default_secure() 的拦截模式数漂移"
    );
    assert_eq!(
        exit_policy.blocked_patterns.len(),
        EXPECTED_BLOCKED_PATTERN_COUNT,
        "出口策略必须保留全部 {EXPECTED_BLOCKED_PATTERN_COUNT} 条拦截模式(UNLEARNABLE 第 1 条:seccomp 不可降)"
    );
    assert_eq!(
        exit_policy.blocked_patterns.len(),
        baseline.blocked_patterns.len(),
        "出口策略与 default_secure() 的拦截模式数必须相等"
    );

    // BlockedPattern 未 derive PartialEq(安全设计:禁止序列化注入),故按字段逐项比对。
    for (index, (exit_pattern, base_pattern)) in exit_policy
        .blocked_patterns
        .iter()
        .zip(baseline.blocked_patterns.iter())
        .enumerate()
    {
        assert_eq!(
            exit_pattern.pattern, base_pattern.pattern,
            "第 {index} 条拦截模式被改写"
        );
        assert_eq!(
            exit_pattern.attack_type, base_pattern.attack_type,
            "第 {index} 条拦截模式的攻击类型被改写"
        );
        assert_eq!(
            exit_pattern.description, base_pattern.description,
            "第 {index} 条拦截模式的描述被改写"
        );
    }
    Ok(())
}

/// ③ allowlist 精确内容:= 基线 18 项 ∪ 4 个生产 program = 22 项。
#[test]
fn exit_policy_allowlist_is_baseline_plus_four_production_programs() -> TestResult {
    let exit_policy = ci_gate_sandbox_policy();
    let baseline = CommandPolicy::default_secure();

    assert_eq!(
        baseline.allowed_commands.len(),
        EXPECTED_BASELINE_ALLOWLIST_COUNT,
        "default_secure() 的白名单条数漂移"
    );

    let actual: BTreeSet<String> = exit_policy.allowed_commands.iter().cloned().collect();
    let expected: BTreeSet<String> = baseline
        .allowed_commands
        .iter()
        .cloned()
        .chain(PRODUCTION_PROGRAMS.iter().map(|name| name.to_string()))
        .collect();

    assert_eq!(
        actual.len(),
        EXPECTED_BASELINE_ALLOWLIST_COUNT + PRODUCTION_PROGRAMS.len(),
        "出口白名单必须恰为 基线 18 项 ∪ 4 个生产 program = 22 项,实际 {actual:?}"
    );
    assert_eq!(
        actual, expected,
        "出口白名单必须等于 default_secure() 基线 ∪ 4 个生产 program"
    );
    for program in PRODUCTION_PROGRAMS {
        assert!(
            actual.contains(program),
            "生产 program {program} 必须在白名单内"
        );
    }
    for program in FORBIDDEN_PROGRAMS {
        assert!(
            !actual.contains(program),
            "{program} 绝不允许进入白名单(shell 启动器 = 绕过全部 4 层防御的通道)"
        );
    }
    Ok(())
}

/// ④ 策略单一实例:连续两次调用返回同一指针(进程级不可变静态,不 clone)。
#[test]
fn exit_policy_is_a_single_static_instance() {
    let first = ci_gate_sandbox_policy();
    let second = ci_gate_sandbox_policy();
    assert!(
        std::ptr::eq(first, second),
        "ci_gate_sandbox_policy() 必须返回同一进程级静态实例"
    );
}
