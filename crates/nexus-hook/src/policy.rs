//! Hook 程序策略 — 从挂载配置派生允许程序集合，拒绝路径穿越。

use std::collections::BTreeSet;
use std::path::{Component, Path};

use crate::config::HookConfig;

/// Hook 执行策略判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    /// 允许执行。
    Allow,
    /// 拒绝执行并携带原因。
    Deny(HookDenyReason),
}

/// Hook 拒绝原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDenyReason {
    /// 程序不在声明集合内。
    ProgramNotAllowed,
    /// 程序路径含父目录/非法组件。
    InvalidProgram,
}

/// 允许执行的程序 basename 集合与最小环境变量白名单。
#[derive(Debug, Clone)]
pub struct HookPolicy {
    allowed_programs: BTreeSet<String>,
    env_allowlist: Vec<String>,
    #[cfg(test)]
    allow_absolute_paths: bool,
}

impl Default for HookPolicy {
    fn default() -> Self {
        Self {
            allowed_programs: BTreeSet::new(),
            env_allowlist: default_env_allowlist(),
            #[cfg(test)]
            allow_absolute_paths: false,
        }
    }
}

fn default_env_allowlist() -> Vec<String> {
    [
        "PATH",
        "HOME",
        "SYSTEMROOT",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

impl HookPolicy {
    /// 从配置声明的全部 Hook 命令首 token 派生程序白名单。
    pub fn from_config(config: &HookConfig) -> Self {
        let mut allowed_programs = BTreeSet::new();
        for specs in config.hooks.values() {
            for spec in specs {
                if let Some(program) = spec.command.split_whitespace().next() {
                    if let Some(name) = Path::new(program).file_name().and_then(|n| n.to_str()) {
                        allowed_programs.insert(name.to_string());
                    }
                }
            }
        }
        Self {
            allowed_programs,
            ..Self::default()
        }
    }

    /// 允许从父进程继承的最小环境变量名。
    pub fn env_allowlist(&self) -> &[String] {
        &self.env_allowlist
    }

    /// 覆盖默认环境白名单（例如 Windows/Unix 宿主按需附加系统变量）。
    pub fn with_env_allowlist<I, S>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.env_allowlist = keys.into_iter().map(Into::into).collect();
        self
    }

    /// 检查程序是否允许执行。
    ///
    /// 生产默认只接受单段 bare basename：拒绝绝对路径、Windows prefix、`/`/`\\`、
    /// `.`/`..` 与未声明程序。测试可在显式 `#[cfg(test)]` 构造下放行平台命令绝对路径。
    pub fn evaluate_program(&self, program: &str) -> HookDecision {
        if program.is_empty() || program == "." || program == ".." {
            return HookDecision::Deny(HookDenyReason::InvalidProgram);
        }
        let path = Path::new(program);
        if path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
            || path.is_absolute()
            || program.contains('/')
            || program.contains('\\')
            // Windows drive prefix 在 Linux 上只是普通 basename，这里显式跨平台拒绝
            || program.as_bytes().get(1) == Some(&b':')
            || program.ends_with(':')
        {
            #[cfg(test)]
            if self.allow_absolute_paths && path.is_absolute() && !program.contains("..") {
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    return HookDecision::Deny(HookDenyReason::InvalidProgram);
                };
                return if self.allowed_programs.contains(name) {
                    HookDecision::Allow
                } else {
                    HookDecision::Deny(HookDenyReason::ProgramNotAllowed)
                };
            }
            return HookDecision::Deny(HookDenyReason::InvalidProgram);
        }
        let mut components = path.components();
        let Some(Component::Normal(_)) = components.next() else {
            return HookDecision::Deny(HookDenyReason::InvalidProgram);
        };
        if components.next().is_some() {
            return HookDecision::Deny(HookDenyReason::InvalidProgram);
        }
        if !self.allowed_programs.contains(program) {
            return HookDecision::Deny(HookDenyReason::ProgramNotAllowed);
        }
        HookDecision::Allow
    }

    #[cfg(test)]
    pub(crate) fn with_absolute_paths_for_tests(mut self) -> Self {
        self.allow_absolute_paths = true;
        self
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::config::{HookSpec, TrustLevel};
    use crate::lifecycle::LifecycleEvent;
    use std::collections::HashMap;

    #[test]
    fn parent_dir_program_is_rejected() {
        let mut hooks = HashMap::new();
        hooks.insert(
            LifecycleEvent::PreToolUse,
            vec![HookSpec {
                command: "../sleep 1".into(),
                timeout_ms: 100,
            }],
        );
        let policy = HookPolicy::from_config(&HookConfig {
            trust: TrustLevel::Trusted,
            hooks,
        });
        assert_eq!(
            policy.evaluate_program("../sleep"),
            HookDecision::Deny(HookDenyReason::InvalidProgram)
        );
    }

    #[test]
    fn env_allowlist_is_minimal() {
        let policy = HookPolicy::default();
        let list = policy.env_allowlist();
        assert!(list.iter().any(|key| key == "PATH"));
        assert!(!list.iter().any(|key| key == "AWS_SECRET_ACCESS_KEY"));
    }

    #[test]
    fn env_allowlist_can_be_overridden() {
        let policy = HookPolicy::default().with_env_allowlist(["CUSTOM_ENV"]);
        assert_eq!(policy.env_allowlist(), ["CUSTOM_ENV".to_string()]);
    }

    #[test]
    fn declared_program_is_allowed() {
        let config =
            HookConfig::from_toml("trust = \"trusted\"\n[[pre_tool_use]]\ncommand = \"echo ok\"\n")
                .unwrap();
        let policy = HookPolicy::from_config(&config);
        assert_eq!(policy.evaluate_program("echo"), HookDecision::Allow);
    }

    #[test]
    fn absolute_and_separator_paths_are_rejected() {
        let policy = HookPolicy::default();
        for program in [
            "/bin/sh",
            "C:\\Windows\\System32\\cmd.exe",
            "./sleep",
            "sub/sleep",
            "sub\\sleep",
            ".",
            "..",
            "C:",
        ] {
            assert_eq!(
                policy.evaluate_program(program),
                HookDecision::Deny(HookDenyReason::InvalidProgram),
                "program={program} 必须被策略拒绝"
            );
        }
    }

    #[test]
    fn absolute_path_is_denied_even_if_basename_was_declared() {
        let config =
            HookConfig::from_toml("trust = \"trusted\"\n[[pre_tool_use]]\ncommand = \"echo ok\"\n")
                .unwrap();
        let policy = HookPolicy::from_config(&config);
        assert_eq!(policy.evaluate_program("echo"), HookDecision::Allow);
        assert_eq!(
            policy.evaluate_program("/bin/echo"),
            HookDecision::Deny(HookDenyReason::InvalidProgram)
        );
    }
}
