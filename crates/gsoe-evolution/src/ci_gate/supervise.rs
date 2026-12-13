use tokio::io::AsyncReadExt;

use seccore::SandboxedChild;

use super::gate::CiGateError;

/// 子进程句柄的两种来源。
///
/// WHY 两种:生产路径只接受**沙箱子进程**(经 ci_gate 唯一出口 `audit_and_spawn` spawn);
/// `#[cfg(test)]` 夹具验证的是 `SupervisedChild` **自身**行为(1 MiB 输出上限 /
/// 进程组回收 / 进程树 kill),其参数含 `|` / `;` / `*` 等被 `blocked_patterns` 拦截的
/// 模式、program 亦为 `powershell.exe` / `sh` / `tasklist` ⇒ 只能走裸 tokio 进程
/// (见 `sandbox_exit` 的 `test_only_*` WHY)。生产编译面**不含** `Raw` 变体。
enum ChildHandle {
    /// 生产:沙箱子进程(`Sandbox::audit_and_spawn` 产物)。
    Sandboxed(SandboxedChild),
    /// test-only:裸 tokio 子进程(测试夹具专用)。
    #[cfg(test)]
    Raw(tokio::process::Child),
}

/// 持有子进程直至输出读取完成；drop 时启动进程树终止并等待回收。
pub(crate) struct SupervisedChild {
    child: Option<ChildHandle>,
    completed: bool,
}

impl SupervisedChild {
    /// 生产构造:包装沙箱子进程。
    pub(crate) fn from_sandboxed(child: SandboxedChild) -> Self {
        Self {
            child: Some(ChildHandle::Sandboxed(child)),
            completed: false,
        }
    }

    /// test-only 构造:包装裸 tokio 子进程(WHY 见 `ChildHandle`)。
    #[cfg(test)]
    pub(crate) fn new(child: tokio::process::Child) -> Self {
        Self {
            child: Some(ChildHandle::Raw(child)),
            completed: false,
        }
    }

    pub(crate) async fn wait_with_output(&mut self) -> Result<std::process::Output, CiGateError> {
        let handle = self
            .child
            .as_mut()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程已被回收".to_string(),
            })?;
        let (stdout, stderr) = match handle {
            ChildHandle::Sandboxed(child) => (child.take_stdout(), child.take_stderr()),
            #[cfg(test)]
            ChildHandle::Raw(child) => (child.stdout.take(), child.stderr.take()),
        };
        let mut stdout = stdout.ok_or_else(|| CiGateError::SubprocessUnavailable {
            reason: "子进程 stdout 未配置管道".to_string(),
        })?;
        let mut stderr = stderr.ok_or_else(|| CiGateError::SubprocessUnavailable {
            reason: "子进程 stderr 未配置管道".to_string(),
        })?;
        let result = tokio::try_join!(
            async {
                match handle {
                    ChildHandle::Sandboxed(child) => child.wait().await,
                    #[cfg(test)]
                    ChildHandle::Raw(child) => child.wait().await,
                }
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
        let handle = self
            .child
            .take()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程已被回收".to_string(),
            })?;
        terminate_handle(handle).await
    }
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if let Some(handle) = self.child.take() {
            // drop 不能 await；由独立任务完成树终止与 wait,kill_on_drop 是 runtime 退出时的最后防线。
            tokio::spawn(async move {
                if let Err(error) = terminate_handle(handle).await {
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

/// 终止并回收子进程句柄(生产与 test-only 共用入口)。
///
/// # WHY 生产路径不再自己拼 `taskkill` / `kill`
///
/// W-V8 Phase 3b:进程树回收已收敛为 `SandboxedChild::kill_process_tree()` —— 它与
/// seccore 的超时路径 / `cleanup_active_processes()` **同源实现**,消除了 ci_gate 侧
/// 两个子进程创建点。失败时退化为 `kill()`(直接子进程)再 `wait()`,逐字保留既有
/// 「工具失败 ⇒ child.kill() 兜底」语义;`wait()` 失败才上抛(既有口径)。
async fn terminate_handle(handle: ChildHandle) -> Result<(), CiGateError> {
    match handle {
        ChildHandle::Sandboxed(mut child) => {
            if let Err(error) = child.kill_process_tree().await {
                tracing::warn!(error = %error, "沙箱进程树回收失败,退化为终止直接子进程");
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
        #[cfg(test)]
        ChildHandle::Raw(child) => cleanup_child(child).await,
    }
}

/// test-only 裸进程树回收(夹具语义:进程未经沙箱,回收工具走 test-only 构造器)。
#[cfg(test)]
async fn cleanup_child(mut child: tokio::process::Child) -> Result<(), CiGateError> {
    // WHY 全路径引用:本函数在模块层(非 `mod tests` 内),用全路径避免与测试模块的
    // 显式 import 产生同名冲突。
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let mut command = super::sandbox_exit::test_only_tokio_command(
            "taskkill",
            &["/PID", &pid.to_string(), "/T", "/F"],
        );
        if let Ok(status) = command.status().await {
            if !status.success() {
                let _ = child.kill().await;
            }
        } else {
            let _ = child.kill().await;
        }
    }
    #[cfg(not(windows))]
    if let Some(pid) = child.id() {
        let mut command =
            super::sandbox_exit::test_only_tokio_command("kill", &["-KILL", &format!("-{pid}")]);
        let group_kill = command.status().await;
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
    use crate::ci_gate::sandbox_exit::{test_only_std_command, test_only_tokio_command};
    use std::time::Duration;

    // ============================================================
    // A5: candidate binding 与子进程回收
    // ============================================================

    #[cfg(windows)]
    fn pid_exists(pid: u32) -> bool {
        // W-V8 P6(Q2):test-only 构造器 —— 跳过策略校验。
        // WHY:`tasklist` 不在生产白名单内,且本夹具验证的是 SupervisedChild 自身行为。
        let output = test_only_std_command("tasklist", &["/FI", &format!("PID eq {pid}"), "/NH"])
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
        // W-V8 P6(Q2):test-only 构造器 —— 跳过策略校验。
        // WHY:`powershell.exe` 不入白名单(Q3),且本夹具显式注入 `CHIMERA_TEST_PID_FILE`
        // (会被 `validate_env` 拒);它验证的是 SupervisedChild 的进程树 kill 行为。
        let child = test_only_tokio_command(
            "powershell.exe",
            &["-NoProfile", "-NonInteractive", "-Command", script],
        )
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
        // W-V8 P6(Q2):test-only 构造器 —— 跳过策略校验。
        // WHY:脚本含 `*`(powershell)与 `|`(sh),二者均被 blocked_patterns 拦截;
        // 删模式 = 违反 UNLEARNABLE 第 1 条,故夹具走 test-only 路径。
        let mut command = {
            #[cfg(windows)]
            {
                test_only_tokio_command(
                    "powershell.exe",
                    &[
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "[Console]::Out.Write('x' * 1048577)",
                    ],
                )
            }
            #[cfg(not(windows))]
            {
                test_only_tokio_command("sh", &["-c", "head -c 1048577 /dev/zero | tr '\\0' x"])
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
        // W-V8 P6(Q2):test-only 构造器 —— 跳过策略校验(WHY 同 stdout 档)。
        let mut command = {
            #[cfg(windows)]
            {
                test_only_tokio_command(
                    "powershell.exe",
                    &[
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        "[Console]::Error.Write('x' * 1048577)",
                    ],
                )
            }
            #[cfg(not(windows))]
            {
                test_only_tokio_command("sh", &["-c", "head -c 1048577 /dev/zero | tr '\\0' x >&2"])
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

        // W-V8 P6(Q2):test-only 构造器 —— 跳过策略校验。
        // WHY:脚本含 `;` 与 `&`(被 blocked_patterns 拦截);本测试的核心断言是
        // 「孙进程随进程组回收」,该前提在策略层不可能成立,故走 test-only 路径。
        let mut command = test_only_tokio_command("sh", &["-c", "sleep 30 & echo $!; wait"]);
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        let mut child = SupervisedChild::new(command.spawn().unwrap());
        // W-V8 Phase 3b:`SupervisedChild.child` 现为 `ChildHandle` 枚举,test-only 夹具
        // 取裸进程 stdout 需先匹配到 `Raw` 变体(生产编译面不含该变体)。
        let mut stdout = match child.child.as_mut() {
            Some(ChildHandle::Raw(raw)) => raw.stdout.take(),
            _ => None,
        }
        .unwrap();
        {
            let mut pid_line = String::new();
            BufReader::new(&mut stdout)
                .read_line(&mut pid_line)
                .await
                .unwrap();
            let descendant_pid = pid_line.trim().parse::<u32>().unwrap();
            match child.child.as_mut() {
                Some(ChildHandle::Raw(raw)) => raw.stdout = Some(stdout),
                _ => {}
            }

            assert!(matches!(
                child.wait_with_timeout(Duration::from_millis(100)).await,
                Err(CiGateError::SubprocessTimeout { .. })
            ));

            for _ in 0..20 {
                // W-V8 P6(Q2):test-only 构造器 —— 跳过策略校验。
                // WHY:`kill` 在生产白名单内,但本探测属测试夹具语义(存活探针),
                // 与生产进程树回收路径分离,避免把测试探针绑到策略演进上。
                let alive = test_only_tokio_command("kill", &["-0", &descendant_pid.to_string()])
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
