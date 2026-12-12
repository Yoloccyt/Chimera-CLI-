use std::path::Path;

use super::gate::CiGateError;
use super::supervise::SupervisedChild;

/// 单条子进程诊断最多保留的 UTF-8 字节数(含截断标记)。
const MAX_STDERR_BYTES: usize = 4096;

/// 将有界诊断限制在固定字节预算内,并保证截断点落在 UTF-8 字符边界。
pub(super) fn bounded_stderr(stderr: &[u8]) -> String {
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
pub(super) async fn run_cargo_subprocess(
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

// ============================================================
// 单元测试(P5.2.1)
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::time::Duration;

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
}
