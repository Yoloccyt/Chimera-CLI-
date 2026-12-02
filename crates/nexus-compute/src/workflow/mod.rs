//! 共享 DAG 调度内核 — L5 领域工作流与 L7 ToolPlan 的统一图/派发/限速底座
//! （x-23 Task 9，关 C-08:L5 需要 DAG 但禁止向上依赖 L7/复制调度器）
//!
//! 对应架构层:L0-B 核心基础面（nexus-compute）
//!
//! # 位置裁决（x-23 歧义裁决 #1）
//! 内核放在 `nexus-compute::workflow` 而非 `nexus-contracts`:contracts 只放
//! 纯类型（Task 8 已定，L0 零 Tokio 铁律），本内核持有 `FuturesUnordered`/
//! `CancellationToken` 等 Tokio 面，compute 是其正确层。
//!
//! # 模块结构
//! - [`graph`]:`DagGraph` 图校验/拓扑推进/就绪队列（Fifo + Priority 双形态,
//!   防饥饿老化）;
//! - [`runner`]:`run_dag` 单所有者调度循环 + `DagDriver` 领域钩子
//!   （绝对 deadline / CancellationToken / 在飞窗口背压 / 失败传播）;
//! - [`resource`]:`ExecutionLimiter` token bucket（gqep ProviderRateLimiter
//!   逐字下沉,取消不耗 token）+ `ResourcePolicy` 资源声明。
//!
//! # 铁律
//! - **零 L5/L7 业务类型引用**:节点 ID/载荷/产出/错误全部类型参数化,
//!   `WorkflowKind`/`ToolPlan` 等只出现在各自 adapter;
//! - **不持锁跨 await**:token bucket 持锁区间为纳秒级纯算术;
//! - **无第二线程池/actor/mpsc 调度器**:在飞集合由 `run_dag` 单点轮询。

pub mod graph;
pub mod resource;
pub mod runner;

pub use graph::{DagBuildError, DagGraph, ReadyEdit, ReadyOrderKind};
pub use resource::{ExecutionLimiter, LimitOutcome, LimitProbe, ResourcePolicy};
pub use runner::{
    run_dag, BoxFuture, Commit, DagConfig, DagDriver, DagExit, DagNode, DagReport, Termination,
};
