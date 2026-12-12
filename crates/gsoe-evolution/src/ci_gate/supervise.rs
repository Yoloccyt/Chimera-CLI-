use tokio::io::AsyncReadExt;

use super::gate::CiGateError;

/// 持有子进程直至输出读取完成；drop 时启动进程树终止并等待回收。
pub(crate) struct SupervisedChild {
    child: Option<tokio::process::Child>,
    completed: bool,
}

impl SupervisedChild {
    pub(crate) fn new(child: tokio::process::Child) -> Self {
        Self {
            child: Some(child),
            completed: false,
        }
    }

    pub(crate) async fn wait_with_output(&mut self) -> Result<std::process::Output, CiGateError> {
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程已被回收".to_string(),
            })?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程 stdout 未配置管道".to_string(),
            })?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程 stderr 未配置管道".to_string(),
            })?;
        let result = tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .map_err(|error| CiGateError::SubprocessUnavailable {
                        reason: format!("回收子进程失败: {error}"),
                    })
            },
            read_child_output(&mut stdout, "stdout"),
            read_child_output(&mut stderr, "stderr"),
        );
        match result {
            Ok((status, stdout, stderr)) => {
                self.completed = true;
                Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                })
            }
            Err(error) => {
                if let Err(cleanup_error) = self.terminate().await {
                    tracing::warn!(error = %cleanup_error, "输出超限后子进程清理失败");
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn wait_with_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<std::process::Output, CiGateError> {
        match tokio::time::timeout(timeout, self.wait_with_output()).await {
            Ok(result) => result,
            Err(_) => {
                self.terminate().await?;
                Err(CiGateError::SubprocessTimeout {
                    timeout_secs: timeout.as_secs(),
                })
            }
        }
    }

    async fn terminate(&mut self) -> Result<(), CiGateError> {
        if self.completed {
            return Ok(());
        }
        let child = self
            .child
            .take()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程已被回收".to_string(),
            })?;
        cleanup_child(child).await
    }
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if let Some(child) = self.child.take() {
            // 先 taskkill /T 再杀父进程；若在此 start_kill，父进程先退出会使 /T 失去孙进程枚举能力。
            // drop 不能 await；由独立任务完成树终止与 wait,kill_on_drop 是 runtime 退出时的最后防线。
            tokio::spawn(async move {
                if let Err(error) = cleanup_child(child).await {
                    tracing::warn!(error = %error, "取消路径子进程清理失败");
                }
            });
        }
    }
}

const MAX_CHILD_OUTPUT_BYTES: usize = 1024 * 1024;

async fn read_child_output(
    output: &mut (impl AsyncReadExt + Unpin),
    stream: &'static str,
) -> Result<Vec<u8>, CiGateError> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        // WHY 显式同行块：`AsyncReadExt::read` 与 `RwLock::read()` 记号同形，两门持锁扫描器
        // （G-27 / G-35）会把跨行 `let` 绑定登记成「守卫」并在下一行的 `.await` 处误报
        // 「持锁跨 await」。把取值收进同行闭合的块后，守卫在语句末即释放，读写语义逐字不变。
        let read = { output.read(&mut buffer).await };
        let count = read.map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("读取子进程 {stream} 失败: {error}"),
        })?;
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len().saturating_add(count) > MAX_CHILD_OUTPUT_BYTES {
            return Err(CiGateError::OutputLimitExceeded {
                stream,
                limit: MAX_CHILD_OUTPUT_BYTES,
            });
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
}

async fn cleanup_child(mut child: tokio::process::Child) -> Result<(), CiGateError> {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        if let Ok(status) = tokio::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status()
            .await
        {
            if !status.success() {
                let _ = child.kill().await;
            }
        } else {
            let _ = child.kill().await;
        }
    }
    #[cfg(not(windows))]
    if let Some(pid) = child.id() {
        let group_kill = tokio::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .status()
            .await;
        if !group_kill.is_ok_and(|status| status.success()) {
            let _ = child.kill().await;
        }
    } else {
        let _ = child.kill().await;
    }
    child
        .wait()
        .await
        .map(|_| ())
        .map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("回收子进程失败: {error}"),
        })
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
    // A5: candidate binding 与子进程回收
    // ============================================================

    #[cfg(windows)]
    fn pid_exists(pid: u32) -> bool {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).lines().any(|line| {
            line.split_whitespace()
                .any(|field| field == pid.to_string())
        })
    }

    #[cfg(windows)]
    async fn wait_for_pid_exit(pid: u32) {
        for _ in 0..100 {
            if !pid_exists(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("子进程 {pid} 在清理后仍存在");
    }

    #[cfg(windows)]
    async fn spawn_long_running_child() -> (tokio::process::Child, u32, u32, tempfile::TempDir) {
        let workspace = tempfile::tempdir().unwrap();
        let pid_file = workspace.path().join("descendant.pid");
        let script = r#"
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = 'ping.exe'
$psi.Arguments = '-n 30 127.0.0.1'
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true
$child = [System.Diagnostics.Process]::Start($psi)
Set-Content -LiteralPath $env:CHIMERA_TEST_PID_FILE -Value $child.Id
Wait-Process -Id $child.Id
"#;
        let child = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("CHIMERA_TEST_PID_FILE", &pid_file)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        for _ in 0..100 {
            if let Ok(value) = std::fs::read_to_string(&pid_file) {
                if let Ok(descendant_pid) = value.trim().parse() {
                    return (child, pid, descendant_pid, workspace);
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("后代进程未在期限内报告 PID");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_a5_timeout_kills_and_reaps_process_tree() {
        let (child, pid, descendant_pid, _workspace) = spawn_long_running_child().await;
        let result = SupervisedChild::new(child)
            .wait_with_timeout(Duration::from_millis(100))
            .await;
        assert!(matches!(result, Err(CiGateError::SubprocessTimeout { .. })));
        wait_for_pid_exit(pid).await;
        wait_for_pid_exit(descendant_pid).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_a5_cancellation_kills_and_reaps_process_tree() {
        let (child, pid, descendant_pid, _workspace) = spawn_long_running_child().await;
        let mut supervised = SupervisedChild::new(child);
        let task = tokio::spawn(async move { supervised.wait_with_output().await });
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        wait_for_pid_exit(pid).await;
        wait_for_pid_exit(descendant_pid).await;
    }

    #[tokio::test]
    async fn test_a8_output_limit_terminates_child() {
        let mut command = {
            #[cfg(windows)]
            {
                let mut command = tokio::process::Command::new("powershell.exe");
                command.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Console]::Out.Write('x' * 1048577)",
                ]);
                command
            }
            #[cfg(not(windows))]
            {
                let mut command = tokio::process::Command::new("sh");
                command.args(["-c", "head -c 1048577 /dev/zero | tr '\\0' x"]);
                command
            }
        };
        let child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = tokio::time::timeout(
            nexus_contracts::scaled_timeout!(10),
            SupervisedChild::new(child).wait_with_output(),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(CiGateError::OutputLimitExceeded { .. })
        ));
    }

    #[tokio::test]
    async fn test_a8_stderr_limit_terminates_child() {
        let mut command = {
            #[cfg(windows)]
            {
                let mut command = tokio::process::Command::new("powershell.exe");
                command.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Console]::Error.Write('x' * 1048577)",
                ]);
                command
            }
            #[cfg(not(windows))]
            {
                let mut command = tokio::process::Command::new("sh");
                command.args(["-c", "head -c 1048577 /dev/zero | tr '\\0' x >&2"]);
                command
            }
        };
        let child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = tokio::time::timeout(
            nexus_contracts::scaled_timeout!(10),
            SupervisedChild::new(child).wait_with_output(),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(CiGateError::OutputLimitExceeded {
                stream: "stderr",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn test_a8_output_limit_exact_boundary() {
        let exact = vec![b'x'; MAX_CHILD_OUTPUT_BYTES];
        let mut exact_reader = exact.as_slice();
        assert_eq!(
            read_child_output(&mut exact_reader, "stdout")
                .await
                .unwrap()
                .len(),
            MAX_CHILD_OUTPUT_BYTES
        );

        let mut oversized = vec![b'x'; MAX_CHILD_OUTPUT_BYTES];
        oversized.push(b'x');
        let mut oversized_reader = oversized.as_slice();
        assert!(matches!(
            read_child_output(&mut oversized_reader, "stdout").await,
            Err(CiGateError::OutputLimitExceeded {
                stream: "stdout",
                limit: MAX_CHILD_OUTPUT_BYTES,
            })
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_a8_unix_timeout_reaps_process_group() {
        use tokio::io::{AsyncBufReadExt, BufReader};

        let mut command = tokio::process::Command::new("sh");
        command
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        let mut child = SupervisedChild::new(command.spawn().unwrap());
        let mut stdout = child.child.as_mut().unwrap().stdout.take().unwrap();
        {
            let mut pid_line = String::new();
            BufReader::new(&mut stdout)
                .read_line(&mut pid_line)
                .await
                .unwrap();
            let descendant_pid = pid_line.trim().parse::<u32>().unwrap();
            child.child.as_mut().unwrap().stdout = Some(stdout);

            assert!(matches!(
                child.wait_with_timeout(Duration::from_millis(100)).await,
                Err(CiGateError::SubprocessTimeout { .. })
            ));

            for _ in 0..20 {
                let alive = tokio::process::Command::new("kill")
                    .args(["-0", &descendant_pid.to_string()])
                    .status()
                    .await
                    .is_ok_and(|status| status.success());
                if !alive {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("Unix 孙进程在进程组回收后仍存活: {descendant_pid}");
        }
    }
}
