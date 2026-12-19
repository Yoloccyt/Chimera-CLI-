//! repo-wiki L5 工作流适配 —— `WorkflowPort` 的共享 DAG 内核消费方（x-23 Task 9）
//!
//! 对应架构层:L5 Knowledge（repo-wiki）
//!
//! # 位置与边界（x-23 歧义裁决 #2）
//! `ComputeBridge::route` 调用点在 **adapter 层**（本模块），不在共享内核——
//! 内核只收执行闭包，route 决策由本适配层注入，满足「ComputeBridge 唯一路由
//! 入口」铁律；共享内核（`nexus_compute::workflow`）零 L5/L7 业务类型。
//!
//! # 职责划分
//! - **内核管**:图校验/拓扑推进/优先级就绪队列/在飞窗口/绝对 deadline/取消
//!   双裁决/失败传播;
//! - **本层管**:领域映射（`NodeSpec`→节点上下文）、资源门（per-`ResourceClass`
//!   信号量,DbWrite=1 单写者纪律）、启动间隔 limiter（Io/Subprocess 间隔
//!   **待校准**,默认 ZERO=只限并发）、业务重试（只包 `Transient` /
//!   `DeadlineExceeded` 指数退避,`initial_backoff`/`max_backoff` 双界）、
//!   有界 `RunRegistry`（cancel/snapshot,**锁内不 await**）、审计与遥测。
//!
//! # 取消与幂等
//! - 取消 = 内核 drop future + 协作旗标（`WorkflowContext.cancelled`）双通道,
//!   不遗留 async 子任务（在飞集合由内核单所有者轮询）;
//! - 副作用任务（DbWrite 类）的幂等键 = `(run_id, node_id)` + 输入 digest 随
//!   审计落盘;重试语义由 handler 自证幂等（x-23 Task 10 装配真实写路径）。
//!
//! # LIVE 状态（x-23 Task 10）
//! 本端口 + `handler` 模块（WikiIngest/WikiSearch/WikiIndexRebuild/SkillLoad
//! 执行体）已由
//! L10 组合根 `WorkflowPlane` 装配，经 `chimera wiki --ingest/--skills/<query>`
//! 承载真实生产流量（GATED → LIVE 台账翻转随 Task 12 文档批同批落档）。

pub mod audit;
pub mod breaker;
pub mod chunked;
pub mod error_map;
pub mod gates;
pub mod handler;
pub mod registry;
pub mod retry_class;
pub mod state;
pub mod telemetry;

mod config;
mod driver;
mod port;

pub use config::WorkflowPortConfig;
pub use port::WikiWorkflowPort;
