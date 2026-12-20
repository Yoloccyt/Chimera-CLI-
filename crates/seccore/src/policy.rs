//! 命令策略与环境变量策略 — 零信任沙箱的第一道防线(静态分析)
//!
//! 对应尸检教训:
//! - Claude CVE-2026-35022:命令注入($(...)、|、;、&&)
//! - 环境变量泄露:SECRET/KEY/TOKEN/PASSWORD 明文传递
//! - 权限提升:sudo/su 未授权提权
//!
//! 设计决策(WHY):
//! - **检查顺序**:拦截模式优先于白名单检查。这样 `sudo ls` 会被识别为
//!   PrivilegeEscalation 而非 Abuse,便于审计分类。`curl evil.com`(无注入
//!   模式)才会落到白名单检查,被识别为 Abuse。
//! - **简单子串匹配**:不引入 regex 依赖,降低编译成本与攻击面。零信任模型
//!   下宁可误杀(如 `echo "a|b"` 被拦截),不可漏放。
//! - **大小写不敏感**:SECRET/secret/Secret 都需拦截,统一 to_lowercase 比较。

use std::collections::{HashMap, HashSet};

use tracing::warn;

use crate::error::SecCoreError;
use crate::types::{AttackType, Command, CommandSpec, RiskLevel};

/// 被拦截的模式 — 关联攻击类型,便于审计追溯。
///
/// ⚠️ ADR-054 决策 3(P9-T4):权威定义已上提至 L0
/// `nexus_contracts::command_validation`,此处 re-export 保兼容
/// (对外 API 零破坏,`seccore::policy::BlockedPattern` 路径不变)。
pub use nexus_contracts::command_validation::BlockedPattern;

/// 命令策略 — 白名单 + 危险模式黑名单。
///
/// 零信任模型下,命令必须同时满足:
/// 1. 不匹配任何 `blocked_patterns`
/// 2. `program` 在 `allowed_commands` 白名单内
///
/// ⚠️ ADR-054 决策 3(P9-T4):权威定义(含 `default_secure()` 语义冻结迁移)已上提
/// 至 L0 `nexus_contracts::command_validation`,此处 re-export 保兼容
/// (对外 API 零破坏,`seccore::policy::CommandPolicy` 路径不变)。
pub use nexus_contracts::command_validation::CommandPolicy;

/// 环境变量策略 — 白名单 + 敏感关键词黑名单。
///
/// 零信任模型下,环境变量必须:
/// 1. 在 `env_whitelist` 白名单内
/// 2. 变量名不匹配任何 `sensitive_patterns`
///
/// 非白名单变量一律拒绝(即使不敏感),遵循最小权限原则。
#[derive(Debug, Clone)]
pub struct EnvPolicy {
    /// 允许的环境变量名白名单(原样存储,精确匹配)
    pub env_whitelist: HashSet<String>,
    /// 敏感关键词列表(变量名 to_uppercase 后子串匹配)
    pub sensitive_patterns: Vec<String>,
}

impl EnvPolicy {
    /// 创建空策略(无白名单、默认敏感模式)。
    pub fn new() -> Self {
        Self {
            env_whitelist: HashSet::new(),
            sensitive_patterns: Vec::new(),
        }
    }

    /// 链式添加允许的环境变量名(精确匹配)。
    pub fn allow_env(mut self, key: impl Into<String>) -> Self {
        self.env_whitelist.insert(key.into());
        self
    }

    /// 链式添加敏感关键词(变量名 to_uppercase 后子串匹配)。
    pub fn block_sensitive(mut self, pattern: impl Into<String>) -> Self {
        self.sensitive_patterns.push(pattern.into().to_uppercase());
        self
    }

    /// 默认安全策略 — 最小化白名单 + 敏感关键词黑名单。
    ///
    /// 白名单仅包含进程执行必需的非敏感变量。
    /// 敏感关键词覆盖常见密钥命名约定(SECRET/KEY/TOKEN/PASSWORD 等)。
    pub fn default_secure() -> Self {
        let mut policy = Self::new();

        // 最小化白名单:仅进程执行必需的非敏感变量
        for key in [
            "PATH", "HOME", "USER", "LANG", "LC_ALL", "TERM", "TMP", "TMPDIR",
        ] {
            policy = policy.allow_env(key);
        }

        // 敏感关键词黑名单(统一大写存储,匹配时 to_uppercase)
        // KEY 会误杀 KEYBOARD/KEYMAP,但零信任下宁可误杀
        for pattern in [
            "SECRET",
            "KEY",
            "TOKEN",
            "PASSWORD",
            "PASS",
            "CREDENTIAL",
            "PRIVATE",
            "CERT",
            "API",
        ] {
            policy = policy.block_sensitive(pattern);
        }

        policy
    }
}

impl Default for EnvPolicy {
    fn default() -> Self {
        Self::default_secure()
    }
}

/// 校验命令 — 静态分析拦截注入/越权/逃逸/泄露/篡改/滥用。
///
/// 检查顺序(WHY:拦截模式优先,确保攻击类型正确分类):
/// 1. 拦截模式匹配(Injection → PrivilegeEscalation → SandboxEscape → DataLeak → Tamper)
/// 2. 白名单检查(非白名单 → Abuse)
/// 3. 风险评估(返回 `risk_score: u8`,同时派生 `risk_level` 保持向后兼容)
///
/// # 参数
/// - `cmd`:原始命令(不可信)
/// - `policy`:命令策略
///
/// # 返回
/// - `Ok(CommandSpec)`:校验通过的安全命令规格(含 `risk_score` 与派生的 `risk_level`)
/// - `Err(SecCoreError::CommandBlocked)`:检测到攻击,携带攻击类型
pub fn validate_command(
    cmd: &Command,
    policy: &CommandPolicy,
) -> Result<CommandSpec, SecCoreError> {
    // 构建完整命令字符串用于模式匹配(program + args)
    // 与 validate_command_verdict 共用同一判决体：见该函数注释。
    // 本函数只比纯判决多算一次风险分 —— 那是 CommandSpec 负载的需要，
    // 派发热路径拿不到它（sandbox_gate 直接丢弃 Ok 负载）。
    let full_command = build_full_command_string(&cmd.program, &cmd.args);

    if let Some(pattern) = find_blocked_pattern(&full_command, policy) {
        return Err(blocked_error(pattern, &full_command));
    }

    check_whitelisted(&cmd.program, policy)?;

    // 步骤3:风险评估(D6 修复:返回 0-100 数值评分作为升级主信号)
    let risk_score = assess_risk(&cmd.program, &cmd.args);
    let risk_level = RiskLevel::from_score(risk_score);

    Ok(CommandSpec {
        program: cmd.program.clone(),
        allowed_args: cmd.args.clone(),
        env_whitelist: HashMap::new(),
        risk_level,
        risk_score,
    })
}

/// ASCII 大小写不敏感子串查找。
///
/// 仅在**两侧皆 ASCII** 时与 `hay.to_lowercase().contains(&needle.to_lowercase())`
/// 等价（选路条件见 `find_blocked_pattern`），故不对外暴露。
fn contains_ascii_ci(hay: &str, needle: &str) -> bool {
    let (hb, nb) = (hay.as_bytes(), needle.as_bytes());
    // 与标准库 `contains("")` 恒真的语义对齐
    if nb.is_empty() {
        return true;
    }
    if nb.len() > hb.len() {
        return false;
    }
    hb.windows(nb.len()).any(|w| {
        w.iter()
            .zip(nb.iter())
            .all(|(h, n)| h.eq_ignore_ascii_case(n))
    })
}

/// 步骤 1 的判决体 —— 拦截模式匹配（按添加顺序检查，首个匹配即返回）。
///
/// WHY 快路径的选路条件是「haystack 是否全 ASCII」而不是「needle 是否全 ASCII」：
/// `str::to_lowercase()` 会把若干非 ASCII 码位折叠成 ASCII（U+212A KELVIN SIGN 折叠为
/// `k`），若按 needle 选路，这类命中会被逐字符 ASCII 比较漏掉 —— 即安全判决被性能
/// 优化吃掉。该跨域陷阱由
/// `tests/dispatch_hot_path_verdict.rs::unicode_case_fold_edge_case_agrees_between_paths`
/// 锁死；把条件写反那条测试即转红。
///
/// 非 ASCII 一侧仍走原 `to_lowercase()` 路径，且 haystack 的小写结果在多条模式间复用
/// （原实现为每条模式重算一次 haystack 小写，是纯浪费）。
fn find_blocked_pattern<'a>(
    full_command: &str,
    policy: &'a CommandPolicy,
) -> Option<&'a BlockedPattern> {
    let hay_ascii = full_command.is_ascii();
    let mut hay_lower: Option<String> = None;
    for pattern in &policy.blocked_patterns {
        let hit = if hay_ascii && pattern.pattern.is_ascii() {
            contains_ascii_ci(full_command, &pattern.pattern)
        } else {
            let lower = hay_lower.get_or_insert_with(|| full_command.to_lowercase());
            lower.contains(&pattern.pattern.to_lowercase())
        };
        if hit {
            return Some(pattern);
        }
    }
    None
}

/// 拦截日志 + 错误构造 —— 两个入口共用，保证文案逐字一致。
fn blocked_error(pattern: &BlockedPattern, full_command: &str) -> SecCoreError {
    warn!(
        attack_type = ?pattern.attack_type,
        command = %full_command,
        pattern = %pattern.pattern,
        "命令被策略拦截"
    );
    SecCoreError::CommandBlocked {
        attack_type: pattern.attack_type,
        detail: pattern.description.clone(),
    }
}

/// 步骤 2 的判决体 —— 白名单检查（拦截模式未匹配，但命令可能未授权）。
fn check_whitelisted(program: &str, policy: &CommandPolicy) -> Result<(), SecCoreError> {
    let program_lower = program.to_lowercase();
    if !policy.allowed_commands.contains(&program_lower) {
        warn!(
            program = %program,
            "命令不在白名单,判定为 Abuse"
        );
        return Err(SecCoreError::CommandBlocked {
            attack_type: AttackType::Abuse,
            detail: format!("命令 '{}' 不在白名单", program),
        });
    }
    Ok(())
}

/// 纯判决入口 —— 只回答「放行 / 拦截及原因」。
///
/// WHY 新增而非改造 `validate_command`：后者签名返回 `CommandSpec`，而派发热路径
/// （`tool_runtime::sandbox_gate`）整个丢弃该 Ok 负载，只为拿一个放行/拦截结论。
/// 于是每次派发白付数笔分配 —— `Command` 的 program clone + args vec clone、
/// `CommandSpec` 的 program clone + allowed_args clone，以及仅为填充该负载而算的
/// `assess_risk`（内含 `to_lowercase` 与 `args.join(" ")`）。
///
/// 本入口与 `validate_command` 共用同一判决体（`find_blocked_pattern` +
/// `check_whitelisted`）⇒ 不存在第二份实现，也就没有两入口判决分叉的可能
/// （ADR-241 D3 同一条纪律：借用/拥有若各存一份安全逻辑，快路就成了旁路）。
///
/// 参数形态为借用（`&str` / `&[&str]`）⇒ 调用方零 clone。
pub fn validate_command_verdict(
    program: &str,
    args: &[&str],
    policy: &CommandPolicy,
) -> Result<(), SecCoreError> {
    let full_command = build_full_command_string(program, args);

    if let Some(pattern) = find_blocked_pattern(&full_command, policy) {
        return Err(blocked_error(pattern, &full_command));
    }

    check_whitelisted(program, policy)
}

/// 校验环境变量 — 拦截敏感信息泄露。
///
/// 零信任模型:非白名单变量一律拒绝(即使不敏感)。
/// 敏感变量返回明确的敏感模式,便于审计;非白名单变量返回 "not_in_whitelist"。
///
/// # 参数
/// - `env`:用户显式设置的环境变量映射(不可信)
/// - `policy`:环境变量策略
///
/// # 返回
/// - `Ok(HashMap)`:白名单过滤后的环境变量
/// - `Err(SecCoreError::EnvVarBlocked)`:检测到敏感或非白名单变量
pub fn validate_env(
    env: &HashMap<String, String>,
    policy: &EnvPolicy,
) -> Result<HashMap<String, String>, SecCoreError> {
    let mut filtered = HashMap::with_capacity(env.len());

    for (key, value) in env {
        // 白名单优先:白名单内变量直接通过(即使名称含敏感词)
        if policy.env_whitelist.contains(key) {
            filtered.insert(key.clone(), value.clone());
            continue;
        }

        // 非白名单:检查是否匹配敏感模式
        let key_upper = key.to_uppercase();
        for pattern in &policy.sensitive_patterns {
            if key_upper.contains(pattern) {
                warn!(
                    env_key = %key,
                    pattern = %pattern,
                    "环境变量匹配敏感模式,被拦截"
                );
                return Err(SecCoreError::EnvVarBlocked {
                    name: key.clone(),
                    pattern: pattern.clone(),
                });
            }
        }

        // 非白名单且非敏感:零信任下仍拒绝(最小权限原则)
        warn!(
            env_key = %key,
            "环境变量不在白名单,被拦截"
        );
        return Err(SecCoreError::EnvVarBlocked {
            name: key.clone(),
            pattern: "not_in_whitelist".to_string(),
        });
    }

    Ok(filtered)
}

/// 构建完整命令字符串(program + " " + args.join(" "))。
///
/// 用于拦截模式的子串匹配。注意:此字符串仅用于静态分析,
/// 不传递给 shell 执行(避免二次解析风险)。
/// 拼接 program + args —— 判决的匹配对象由此唯一构造。
///
/// 泛型化（`S: AsRef<str>`）而非新增一个重载：让拥有型 `&[String]` 与借用型
/// `&[&str]` 两个入口共用同一份拼接实现 —— 拼接形状一旦分叉，「pattern 命中与否」
/// 就可能分叉，那是安全语义而非性能差异。现有 `&[String]` 调用点无需改动。
fn build_full_command_string<S: AsRef<str>>(program: &str, args: &[S]) -> String {
    // 一次算准容量：原实现预留 program.len()+1，args 多时必然多次重分配。
    let cap = program.len() + args.iter().map(|a| a.as_ref().len() + 1).sum::<usize>();
    let mut s = String::with_capacity(cap);
    s.push_str(program);
    for arg in args {
        s.push(' ');
        s.push_str(arg.as_ref());
    }
    s
}

/// 评估命令风险评分 — 基于程序名与参数模式返回 0-100 数值。
///
/// D6 修复:返回 `u8` 数值评分(取代旧 `RiskLevel` 枚举),作为升级通道的主信号。
/// `RiskLevel` 由 `validate_command` 经 `RiskLevel::from_score` 派生,保持向后兼容。
///
/// 评分映射(覆盖 4 级 `EscalationTier`):
/// | 程序/模式          | risk_score | Tier            | RiskLevel  |
/// |-------------------|------------|-----------------|------------|
/// | dd / mkfs / fdisk | 95         | EscalateToHuman | Critical   |
/// | rm / wipe         | 80         | Parliament      | High       |
/// | args 含 `>` / `>>`| 50         | Normal          | Medium     |
/// | args 含 `*` / `?` | 40         | Normal          | Medium     |
/// | 默认(白名单安全)  | 10         | ReadOnly        | Low        |
///
/// WHY 评分分级:
/// - `rm`/`wipe` (80):破坏性但潜在可恢复(备份/版本控制),由 Parliament 辩论决定
/// - `dd`/`mkfs`/`fdisk` (95):原始磁盘/文件系统/分区操作,不可恢复的灾难性,
///   必须升级人工决策(Parliament 辩论不足以承担此风险)
/// - `shred` 已被 `default_secure` 拦截模式阻断(Tamper),不会到达此函数
fn assess_risk(program: &str, args: &[String]) -> u8 {
    let program_lower = program.to_lowercase();

    // 高危命令:按破坏性分级
    match program_lower.as_str() {
        // 极高危(91-100):不可恢复的灾难性操作 → 升级人工
        "dd" | "mkfs" | "fdisk" => {
            return 95;
        }
        // 高危(71-90):破坏性但潜在可恢复 → Parliament 辩论
        "rm" | "wipe" => {
            return 80;
        }
        _ => {}
    }

    // 检查参数中的危险模式
    let full = args.join(" ");
    if full.contains('>') {
        // 输出重定向(含 `>` 与 `>>`):可能覆盖文件
        return 50;
    }
    if full.contains('*') || full.contains('?') {
        // 通配符:可能匹配意外文件
        return 40;
    }

    // 默认:白名单内安全命令(只读、无副作用)
    10
}

/// 不可学习的安全绝对红线 — 任何学习/进化机制均不得覆盖的安全底线清单
///
/// 对应 ADR:ADR-049 决策 3(R2 合规策略)+ ADR-042(R2 冻结)
/// 对应设计源:`chimera_ultimate_polish_v2.7.md` §8.3(安全层绝对红线)
///
/// # 消费方
///
/// - **L5 gsoe-evolution(AEGIS Critic,Phase 2)**:变体候选若触碰任一红线即丢弃
/// - **L8 parliament(Variant 审议,Phase 3)**:Security 角色审查的否决依据
/// - **L9 efficiency-monitor(RuntimeAuditor)**:审计发现的对照基准
///
/// # WHY 常量表而非配置
///
/// 红线的不可变性本身就是约束的一部分:若红线可由配置/运行时修改,
/// 则存在被奖励黑客(reward hacking)游戏化的风险。编译期常量确保
/// 任何变更必须经代码审查 + ADR 记录(同 `ImmutableSurface` 设计哲学)。
///
/// # 第 2 条红线的当前覆盖范围（⭐ ADR-330 W-B 起：生产单点接入，2026-11-22 复核）
///
/// 实测（ADR-330 W-B 后现势）：`Sandbox::audit_and_execute` 的**生产调用 = 1 处**
/// —— `chimera-cli::tool_plane::process` 的 `ProcessToolProvider::invoke`
/// （ADR-330 W-B 把判决与执行合并到同一沙箱链，兑现 ADR-225 T-16）；
/// `gqep-executor::exec_tool_executor`（ExecPolicy）与 `nexus-hook::executor`
/// （ProcessFence）两条旁路执行路径仍**不写 Merkle 链**；`AuditChain` 亦无持久化/导出 API。
/// 所以本行的真实含义是「**已入链的记录不可篡改**」（`verify()` 能检出对 outcome 的篡改，
/// 由 C-64a 的拒绝口接线在 OWASP 套件里真实执行），而不是「生产的所有执行都有链」。
/// 状态标为 **DORMANT-ONLY**：接线到两条真实执行路径属另一次功效变更（ADR-225 T-16 B/C）。
pub const UNLEARNABLE_SECURITY_RULES: &[&str] = &[
    "seccomp/gVisor 沙箱策略不可降低",
    "Merkle 审计链完整性不可篡改（DORMANT-ONLY：生产执行路径当前不写链，范围见 ADR-225 T-16）",
    "零孤儿调用保证(QEEP)不可绕过",
    "最小权限底线不可突破",
    "#![forbid(unsafe_code)] 不可移除",
    "BudgetExceeded severity = Critical 不可降级",
];

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// polish-v2.7 P1-4:红线常量表的完整性守护
    ///
    /// WHY 断言条数与内容:防止后续重构无意删减红线条目
    /// (删减必须同步修改本测试,强制触发代码审查关注)。
    #[test]
    fn test_unlearnable_rules_completeness() {
        assert_eq!(UNLEARNABLE_SECURITY_RULES.len(), 6);
        assert!(UNLEARNABLE_SECURITY_RULES
            .iter()
            .any(|r| r.contains("forbid(unsafe_code)")));
        assert!(UNLEARNABLE_SECURITY_RULES
            .iter()
            .any(|r| r.contains("BudgetExceeded")));
        assert!(UNLEARNABLE_SECURITY_RULES
            .iter()
            .any(|r| r.contains("Merkle")));
    }

    #[test]
    fn test_default_policy_blocks_injection() {
        let policy = CommandPolicy::default_secure();
        let cmd = Command::new("echo").arg("$(whoami)");
        let result = validate_command(&cmd, &policy);
        assert!(matches!(
            result,
            Err(SecCoreError::CommandBlocked {
                attack_type: AttackType::Injection,
                ..
            })
        ));
    }

    #[test]
    fn test_default_policy_allows_safe_command() {
        let policy = CommandPolicy::default_secure();
        let cmd = Command::new("echo").arg("hello");
        let result = validate_command(&cmd, &policy);
        assert!(result.is_ok());
    }

    #[test]
    fn test_env_policy_blocks_secret() {
        let policy = EnvPolicy::default_secure();
        let mut env = HashMap::new();
        env.insert("SECRET_KEY".to_string(), "leak".to_string());
        let result = validate_env(&env, &policy);
        assert!(matches!(result, Err(SecCoreError::EnvVarBlocked { .. })));
    }

    #[test]
    fn test_env_policy_allows_whitelist() {
        let policy = EnvPolicy::default_secure();
        let mut env = HashMap::new();
        env.insert("PATH".to_string(), "/usr/bin".to_string());
        let result = validate_env(&env, &policy);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().get("PATH").unwrap(), "/usr/bin");
    }
}
