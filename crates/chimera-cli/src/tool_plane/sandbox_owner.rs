//! SandboxOwner — 进程内唯一 Sandbox 所有者（L4 第二波 W1-A，修 P-4 观测面分裂）
//!
//! # 修复的病灶（P-4）
//! 此前生产域并存两个独立 `seccore::Sandbox` 实例：
//! ① `tool_plane/process.rs` 的 `ProcessToolProvider` 自持实例 —— 承载全部真实
//!   命令执行（`audit_and_execute`），但**未接**拦截率周期报告器；
//! ② `experience_loop.rs` 自建实例 —— 只跑 `spawn_interception_reporter`，
//!   但从不执行任何命令（其 `InterceptorStats` 恒为零）。
//! 结果：`SecurityInterceptionReported` 事件只由实例②发布，而实例①承载全部
//! 真实拦截 ⇒ 拦截率统计**系统性低估**（观测失真）。
//!
//! # 目标形态
//! 本类型持有唯一 Sandbox 实例；执行链（ProcessToolProvider）与观测链
//! （experience_loop 的拦截率报告器）经同一 `Arc<SandboxOwner>` 共享之。
//! `InterceptorStats` 本体是实例内 `Arc` 原子计数，`SandboxOwner::new` 时抓取
//! 句柄副本，故观测链无需等待租赁即可采样（与执行链所见计数严格同源）。
//!
//! # 事件面决策（如实登记）
//! 统一实例**不挂 EventBus**。原实例②虽挂总线但从不执行命令（其
//! `SandboxViolation` 发布路径是死面）；实例①本就不挂总线。统一后不挂 =
//! 生产事件流零变化（R-07 安全），仅统计观测面收敛为单一真源。

use std::sync::{Arc, Mutex, OnceLock};

use seccore::InterceptorStats;

/// 组合根唯一 Sandbox 所有者 —— 执行链与观测链共享同一实例（P-4）。
pub struct SandboxOwner {
    /// 串行闸门：许可数 = 1，并发 with_lease 调用方在此排队。
    /// WHY 信号量而非把 MutexGuard 跨 await 持有：SemaphorePermit 是
    /// async 原生设施（设计上就是跨 await 持有的排队凭证），不触发
    /// 「持锁跨 await」红线（§4.4-1）；在其保护下 take/put-back 的
    /// 不变量不会竞争失败（保留错误仅为纵深防御）。
    lease_gate: Arc<tokio::sync::Semaphore>,
    /// 唯一沙箱实例。同步互斥锁只保护瞬时 take/put-back，guard 不跨 await。
    sandbox: Arc<Mutex<Option<seccore::Sandbox>>>,
    /// 执行期间无需租赁即可读取的在飞进程登记。
    active_processes: seccore::sandbox::ActiveProcesses,
    /// 拦截统计句柄 —— `new` 时从 Sandbox 抓取（`interception_stats_handle`
    /// 返回实例内 Arc 的克隆），与实例内计数器严格同一对象。
    /// WHY 独立存一份：观测链（周期报告器）是 sync 起点，不应为读统计
    /// 去锁异步 Mutex（可能恰逢租赁中），句柄副本零锁直达。
    stats: Arc<InterceptorStats>,
}

impl SandboxOwner {
    /// 构造所有者，抓取拦截统计句柄。
    pub fn new(sandbox: seccore::Sandbox) -> Self {
        let stats = sandbox.interception_stats_handle();
        let active_processes = sandbox.active_processes();
        Self {
            lease_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            sandbox: Arc::new(Mutex::new(Some(sandbox))),
            active_processes,
            stats,
        }
    }

    /// 租赁唯一沙箱执行一段异步操作 —— 串行闸门 + take/put-back 模式（ADR-330 D2）：
    /// ① 获取串行许可（并发调用方排队）；② take 取出 Sandbox（独占所有权）；
    /// ③ drop guard；④ 无 guard 状态下 await `f`；⑤ put-back 归还
    /// （无论成功失败——Sandbox 状态可复用）。持锁禁跨 await 红线由
    /// 「许可（非锁）排队 + guard 不跨 await」组合合规满足。
    ///
    /// # 取消语义
    /// 租赁所有权由 RAII guard 持有；即使 `f` 被 abort/drop，guard 也会同步
    /// 归还沙箱，使后续 cleanup barrier 能回收在飞进程。
    ///
    /// # 错误
    /// - 租赁不变量破坏 → `SecCoreError::SandboxError`
    /// - `f` 自身错误原样上抛
    pub async fn with_lease<R, F>(&self, f: F) -> Result<R, seccore::SecCoreError>
    where
        F: AsyncFnOnce(&mut seccore::Sandbox) -> Result<R, seccore::SecCoreError>,
    {
        // 许可跨 await 持有至租赁结束 —— 信号量凭证非互斥锁，属 async 排队设施
        let _permit = self.lease_gate.acquire().await.map_err(|_| {
            seccore::SecCoreError::SandboxError(
                "sandbox owner 串行闸门已关闭（所有者被销毁）".to_string(),
            )
        })?;

        let sandbox = {
            let mut guard = self
                .sandbox
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take().ok_or_else(|| {
                seccore::SecCoreError::SandboxError(
                    "sandbox owner 租赁不变量破坏:实例已被租出（闸门串行语义被破坏）".to_string(),
                )
            })?
        };

        let mut lease = SandboxLease {
            sandbox: Some(sandbox),
            storage: Arc::clone(&self.sandbox),
        };
        let sandbox = lease.sandbox.as_mut().ok_or_else(|| {
            seccore::SecCoreError::SandboxError("sandbox owner 租赁不变量破坏:实例缺失".to_string())
        })?;
        f(sandbox).await
    }

    /// 当前仍待回收的本地进程 PID 快照。
    #[must_use]
    pub fn active_process_ids(&self) -> Vec<u32> {
        self.active_processes.ids()
    }

    /// 拦截统计句柄 —— 与沙箱实例内计数器同一 Arc（观测链采样口，P-4 核心）。
    #[must_use]
    pub fn interception_stats(&self) -> Arc<InterceptorStats> {
        Arc::clone(&self.stats)
    }
}

/// 取消安全的沙箱租赁；Drop 在 provider future 被 abort 时同步归还实例。
struct SandboxLease {
    sandbox: Option<seccore::Sandbox>,
    storage: Arc<Mutex<Option<seccore::Sandbox>>>,
}

impl Drop for SandboxLease {
    fn drop(&mut self) {
        let mut guard = self
            .storage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sandbox) = self.sandbox.take() {
            guard.replace(sandbox);
        }
    }
}

/// 进程内唯一所有者槽（与 `SHARED_TOOL_PLANE` 同模式）。
///
/// WHY 单例而非组合根参数下传：`assemble_tool_plane` 位于静态 OnceLock
/// 缓存内，且 standalone `chimera tool` 路径不经组合根 `build()` 即可进入
/// —— 所有者必须自给构造。首调决定缓存（多装配一次是良性浪费，
/// 两个实例同时存活才会让拦截统计口径分裂，故必须单例）。
static SHARED_SANDBOX_OWNER: OnceLock<Arc<SandboxOwner>> = OnceLock::new();

/// 取进程内唯一 SandboxOwner（首调构造：默认安全策略 + 30s 超时，
/// 与原 `ProcessToolProvider` 自持实例配置逐位一致）。
#[must_use]
pub fn shared_sandbox_owner() -> Arc<SandboxOwner> {
    SHARED_SANDBOX_OWNER
        .get_or_init(|| {
            Arc::new(SandboxOwner::new(
                seccore::Sandbox::with_default_policy()
                    .with_timeout(std::time::Duration::from_millis(30_000)),
            ))
        })
        .clone()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// 契约测试（W1-A）：并发 N 次 with_lease 的 Merkle 块序严格递增。
    ///
    /// 锁串行性机证：每次租赁内 `audit_and_execute`（被拦命令）恰追加 1 个
    /// 审计块；若租赁真被串行化，N 次租赁观察到的链长必是 {1..=N} 无重复
    /// （并发漏洞会表现为重复链长/丢失块）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn sandbox_owner_lease_serializes() {
        let owner = Arc::new(SandboxOwner::new(seccore::Sandbox::with_default_policy()));
        let n = 8;
        let mut tasks = Vec::new();
        for _ in 0..n {
            let owner = Arc::clone(&owner);
            tasks.push(tokio::spawn(async move {
                // 单次租赁内完成「追加审计块 + 读回链长」：租赁互斥保证
                // 读数即本次追加后的即时链长，跨任务必为 {1..=N} 无重复
                // （并发漏洞会表现为重复链长/丢失块）。
                owner
                    .with_lease(async |sandbox: &mut seccore::Sandbox| {
                        // 注入型命令被静态判决拦截：审计链追加拒绝块，不 spawn 进程
                        sandbox
                            .audit_and_execute(seccore::Command {
                                program: "echo".to_string(),
                                args: vec!["$(whoami)".to_string()],
                                env: std::collections::HashMap::new(),
                                cwd: None,
                            })
                            .await
                            .expect_err("注入型命令应被拦截");
                        Ok::<usize, seccore::SecCoreError>(sandbox.audit_chain.len())
                    })
                    .await
                    .expect("租赁执行应成功")
            }));
        }
        let mut lengths: Vec<usize> = Vec::new();
        for t in tasks {
            lengths.push(t.await.expect("租赁任务不应 panic"));
        }
        lengths.sort_unstable();
        let expected: Vec<usize> = (1..=n).collect();
        assert_eq!(
            lengths, expected,
            "并发租赁应严格串行：N 次租赁观察到的链长恰为 1..=N 无重复"
        );
    }

    /// 回归测试（W1-A，P-4 修复锁）：经 owner 的拦截计数完整 ——
    /// 1 次被拦 + 1 次放行后 InterceptorStats 计数 = (total=2, blocked=1)。
    /// 修复前执行链实例无报告器挂载，统计恒低估为零。
    #[tokio::test]
    async fn interceptor_stats_not_undercounted() {
        let owner = Arc::new(SandboxOwner::new(seccore::Sandbox::with_default_policy()));

        // 1 次被拦：注入型命令静态判决拒绝
        owner
            .with_lease(async |sandbox: &mut seccore::Sandbox| {
                sandbox
                    .audit_and_execute(seccore::Command {
                        program: "echo".to_string(),
                        args: vec!["$(whoami)".to_string()],
                        env: std::collections::HashMap::new(),
                        cwd: None,
                    })
                    .await
            })
            .await
            .expect_err("注入型命令应被拦截");

        // 1 次放行：安全命令真实执行（whoami 在 Windows/Unix 均为独立可执行文件）
        owner
            .with_lease(async |sandbox: &mut seccore::Sandbox| {
                sandbox
                    .audit_and_execute(seccore::Command {
                        program: "whoami".to_string(),
                        args: Vec::new(),
                        env: std::collections::HashMap::new(),
                        cwd: None,
                    })
                    .await
            })
            .await
            .expect("安全命令应放行执行");

        // 观测链采样口（与周期报告器同一入口）应看到完整计数
        let (total, blocked) = owner.interception_stats().snapshot();
        assert_eq!(
            (total, blocked),
            (2, 1),
            "拦截统计应完整覆盖执行链：total=2（拦1+放1），blocked=1"
        );
    }
}
