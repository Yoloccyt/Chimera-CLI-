use std::time::Duration;

use nexus_compute::TaskKind;

use crate::workflow::breaker::BreakerPolicy;
use crate::WikiError;

/// 端口配置（背压与资源界）
#[derive(Debug, Clone)]
pub struct WorkflowPortConfig {
    /// 有界 RunRegistry 容量（满载拒绝新提交 = 显式背压）
    pub max_runs: usize,
    /// 全局在飞节点窗口上限（内核 `DagConfig::max_parallel`）
    pub max_parallel: usize,
    /// 运行级绝对 deadline 上限（节点级 deadline 另由
    /// `NodeSpec::budget.max_duration` 在 future 内自裁）
    pub run_timeout: Duration,
    /// DbRead 并发上限
    pub db_read_concurrency: usize,
    /// Cpu 并发上限
    pub cpu_concurrency: usize,
    /// Io 并发上限
    pub io_concurrency: usize,
    /// Subprocess 并发上限
    pub subprocess_concurrency: usize,
    /// Io 相邻启动最小间隔（**待校准**,ZERO = 不限启动间隔,只限并发）
    pub io_start_interval: Duration,
    /// Subprocess 相邻启动最小间隔（**待校准**,ZERO = 不限启动间隔,只限并发）
    pub subprocess_start_interval: Duration,
    /// 优先级就绪队列防饥饿阈值（调度循环轮数;0 = 关闭）
    pub aging_tick_threshold: u64,
    /// Cpu 节点路由的 `TaskKind`（ComputeBridge 阈值表归因键）
    pub cpu_task_kind: TaskKind,
    /// 提交幂等键开关（**默认关**）
    ///
    /// WHY 默认关且必须显式开启：重复提交在网络重试 / 编排层重放场景下会产生
    /// 重复副作用（重复写库、重复发事件、重复计费），去重确实有价值；但去重
    /// 会让「同一份提交第二次调用」不再产生新运行，对既有调用方是**行为变更**。
    /// 默认关保证既有行为逐字等价、默认路径连摘要都不计算（零额外开销）。
    ///
    /// 本字段**不进** [`Self::validate`]：`false` 与 `true` 都是合法取值，
    /// 不存在需要 fail-closed 拒绝的非法配置。
    pub idempotency_enabled: bool,
    /// run 级重试预算（**默认 `0` = 不限**）
    ///
    /// # 计的是「重试」而不是「尝试」
    /// 第 1 次尝试不消耗预算；此后每进入一次「退避并重试」消耗 1。`max_attempts = 5`
    /// 的节点在预算为 0 时最多可发生 4 次重试，预算为 1 时只发生 1 次重试
    /// （共 2 次尝试）。
    ///
    /// # WHY 默认 0 = 不限
    /// 节点级 `RetryPolicy::max_attempts` 是既有语义；引入 run 级上限会改变
    /// 「重试到底跑几次」这一既有可观测行为。默认不限保证默认配置与重构前
    /// **逐字等价**（且默认路径连原子量都不碰）。
    ///
    /// # WHY 需要 run 级而非节点级
    /// 节点级上限只能防单个节点自旋，防不住「一个 DAG 里 20 个节点各自重试 3 次」
    /// 把已经劣化的下游打穿；run 级预算是整个运行共享的一份余量，先到先得。
    ///
    /// 本字段**不进** [`Self::validate`]：`0` 与任意 `u32` 都是合法取值。
    pub max_retry_budget: u32,
    /// per-class 失败率熔断策略（**默认 `None` = 不启用**）
    ///
    /// # WHY 默认 `None`
    /// 熔断会**拒绝**本会被执行的节点，是纯粹的 fail-closed 行为变更；默认不启用
    /// 保证默认配置与重构前逐字等价（默认路径连熔断器对象都不构造）。
    ///
    /// # WHY 是 port 级共享而非 per-run
    /// 熔断的价值在于跨运行保护已劣化的下游；per-run 每次重置等于没有熔断。
    ///
    /// # 校验
    /// `Some(policy)` 时 [`Self::validate`] **必须**调用 `policy.validate()` 并上抛
    /// 错误（不静默忽略）；策略的构造期 fail-closed 见 [`BreakerPolicy::new`]。
    pub breaker: Option<BreakerPolicy>,
    /// CPU 节点分块的工作单元上限（**默认 `0` = 退化为现状单闭包**）
    ///
    /// # WHY 默认 `0`
    /// `0` 表示「不分块」：CPU 节点仍走 [`run_cpu_via_bridge`] 的**单闭包**路径，
    /// 默认配置与重构前**逐字等价**（零额外开销、零行为变更）。
    ///
    /// # WHY `> 0` 必须由执行体显式 opt-in
    /// `run_cpu` 的入参是不透明字节，适配层不得擅自切分（详见
    /// [`crate::workflow::chunked`] 模块头）。因此 `> 0` 时该 kind 必须已注册
    /// [`ChunkedCpuTask`]，**未注册即 fail-closed 显式拒绝**——静默回退单闭包会让
    /// 「配了分块却没生效」在观测面上完全不可见。
    ///
    /// # 块间语义
    /// 每一块之间检查协作式取消旗标与绝对 deadline，并 `yield_now` 给内核一个真实的
    /// await/drop 点——这是「CPU 节点可取消」的唯一来源（块内是同步阻塞计算）。
    ///
    /// 本字段**不进** [`Self::validate`]：`0` 与任意正整数都是合法取值。
    pub cpu_chunk_size: usize,
}

impl Default for WorkflowPortConfig {
    fn default() -> Self {
        Self {
            max_runs: 64,
            max_parallel: 8,
            run_timeout: Duration::from_secs(300),
            db_read_concurrency: 8,
            cpu_concurrency: 8,
            io_concurrency: 8,
            subprocess_concurrency: 4,
            // 计划 §3.4:DbWrite/Cpu 默认只限并发;Io/Subprocess 启动间隔待校准
            io_start_interval: Duration::ZERO,
            subprocess_start_interval: Duration::ZERO,
            aging_tick_threshold: 256,
            cpu_task_kind: TaskKind::Generic,
            idempotency_enabled: false,
            // 0 = 不限：默认配置与重构前逐字等价
            max_retry_budget: 0,
            // None = 不启用熔断：默认配置与重构前逐字等价
            breaker: None,
            // 0 = 不分块：默认配置与重构前逐字等价（单闭包路径）
            cpu_chunk_size: 0,
        }
    }
}

impl WorkflowPortConfig {
    /// fail-closed 校验(与 [`crate::WikiConfig::validate`] 同哲学):非法值显式
    /// 拒绝,不静默 clamp。
    ///
    /// WHY:本配置的每一项都直接决定运行时资源面。`max_runs = 0` 会让
    /// `RunRegistry` 恒满,所有提交立刻被拒(背压退化成全拒);`max_parallel = 0`
    /// 会让内核在飞窗口为 0,DAG 永不推进;各类并发上限为 0 会让对应资源门
    /// 信号量恒不可 acquire(`ResourceGates::new` 今日用 `.max(1)` 静默兜底,
    /// 掩盖配置错误);`run_timeout = 0` 会让运行级 deadline 立刻触界。
    /// 这些都是「写错一个 0 就得到一个与预期完全不同、且不报错的系统」,
    /// 必须在校验面显式拒绝。
    ///
    /// WHY 不校验 `io_start_interval` / `subprocess_start_interval`:
    /// `Duration::ZERO` 是既有合法语义 —— 表示「只限并发、不限启动间隔」
    /// (见字段文档与 `ResourceGates::new` 的 `is_zero()` 分支),拒绝 ZERO
    /// 会把默认配置判为非法。
    ///
    /// WHY 不校验 `aging_tick_threshold`:该字段 `0` 表示**关闭**防饥饿
    /// (见字段文档与 `build_graph_and_nodes` 的注释),是合法语义。
    ///
    /// WHY 不校验 `max_retry_budget` / `idempotency_enabled` / `breaker` /
    /// `cpu_chunk_size`:
    /// 前两者 `0` / `false` 分别是「不限」「关闭」的合法语义;`breaker` 为
    /// `Some(_)` 时其非法性由 `BreakerPolicy::new` 的类型级 fail-closed 与本方法
    /// 内的 `policy.validate()` 复检承担,不在本层重复判定;`cpu_chunk_size` 的 `0`
    /// 是「不分块」的合法语义,任意正整数同样合法（未注册执行体的拒绝发生在运行期
    /// 分派面,不在配置面）。
    ///
    /// 本方法只读配置,不触碰 `ResourceGates` 或任何运行时状态。
    pub fn validate(&self) -> Result<(), WikiError> {
        if self.max_runs < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.max_runs 必须 >= 1,实际为 {}",
                self.max_runs
            )));
        }
        if self.max_parallel < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.max_parallel 必须 >= 1,实际为 {}",
                self.max_parallel
            )));
        }
        if self.run_timeout.is_zero() {
            return Err(WikiError::InvalidInput(
                "workflow.run_timeout 必须 > 0,实际为 0".to_string(),
            ));
        }
        if self.db_read_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.db_read_concurrency 必须 >= 1,实际为 {}",
                self.db_read_concurrency
            )));
        }
        if self.cpu_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.cpu_concurrency 必须 >= 1,实际为 {}",
                self.cpu_concurrency
            )));
        }
        if self.io_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.io_concurrency 必须 >= 1,实际为 {}",
                self.io_concurrency
            )));
        }
        if self.subprocess_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.subprocess_concurrency 必须 >= 1,实际为 {}",
                self.subprocess_concurrency
            )));
        }
        // 熔断策略必须显式复检并上抛：非法策略若被静默忽略，运维侧看到的是
        // 「配了熔断」而运行时其实一次都没熔断（或恒熔断）——比没配更危险。
        if let Some(policy) = self.breaker.as_ref() {
            policy.validate()?;
        }
        Ok(())
    }
}
