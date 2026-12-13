//! L5 跨 crate 契约测试套件（W-V7 P8 / SubTask 8.1）。
//!
//! # 本套件锁什么
//! **跨 crate 边界的契约级不变量** —— 也就是「两个 crate 的类型/语义拼在一起时
//! 才成立、任一侧单独看都看不出问题」的那类性质。七个主题子模块各锁一面：
//!
//! | 子模块 | 主题 | 锁的跨 crate 不变量 |
//! |---|---|---|
//! | [`ports`] | 端口语义 | `Arc<dyn Port>` 的 `Send + Sync + 'static` 静态面；端口与 `WikiStore` 固有方法在**同一输入序列**下的输出序列逐项相等；并发调用收敛到同一终态 |
//! | [`errors`] | 错误分类 | L0 `RetryClass` ⇔ L5 `error_map` 信封的**交叉一致性**与「例外集合恰为 4 个 `InvalidInput` 信封变体」；`error_code()` 域段恒为 `wiki`（跨 crate 命名空间隔离） |
//! | [`cancel`] | 取消 | **多节点 DAG** 上取消后的全局守恒（四类计数之和 == `total`）+ 非终态零残留 + 每节点恰好一条终态审计行 |
//! | [`timeout`] | 超时 | 节点级 deadline 与 run 级 deadline 的**嵌套语义**（谁先触界决定归一范围）；两者同值触界时终态**不取决于竞态** |
//! | [`backpressure`] | 背压 | 三条背压路径（registry 满 / 写队列满 / 审计通道满）的**分类—信封—可观测**归一；registry 拒绝**不留幂等键残留**、不递增 `runs_submitted`、不写运行头审计 |
//! | [`idempotency`] | 幂等 | `IdempotencyKey` 的**顺序无关性**（节点/依赖/inputs 声明序）与**内容敏感性**（依赖/优先级/资源/种类扰动必变键） |
//! | [`config`] | 配置边界 | `WikiConfig::from_parts` 的 fail-closed **完备性**（随机越界必 `Err`）与**零副作用**（非法入参不创建 db 文件）；`WorkflowPortConfig::validate` 的零容量拒绝；旧 4 字段线格式与生产基线逐字相等 |
//! | [`spans`] | 调度 span | `submit` / `execute` / `commit` 三个 span 的**运行时**字段断言（`Empty` 字段必须已被 `record`，非 `Empty`） |
//! | [`read_port`] | 读面端口（W-V8 P2） | `WikiReadPort` 的对象安全静态面；11 个读方法在同一输入序列下与 `WikiStore` 固有方法**逐项相等**；边界（`limit=0` / `limit>MAX` / 空 tag / 不存在 entity）逐字一致含错误类型；随机参数等价；`list_anchors_by_entity` 的 `DEFAULT_LIST_LIMIT` 上限行为变更 |
//!
//! # 与既有 47 个 test target 的分工（**不重复**）
//! 既有 target 锁的是**单 crate 内的行为**：每个方法/每个变体/每条路径各自正确。
//! 本套件只锁**它们之间的交叉**：
//! - `l5_port_contract` 逐**方法**单点对拍端口 ≡ 固有方法；本套件锁**序列**与
//!   **并发**下的等价，以及 trait object 的静态 auto-trait 面。
//! - `error_classification_contract` 锁「每个变体的分类与码」，
//!   `workflow_error_map_parity` 锁「新旧信封映射逐字等价」；本套件锁**两者之间**
//!   的交叉一致性（分类派生的信封 ⇔ 集中映射的信封）与例外集合的**完备性**。
//! - `workflow_cancel_terminal_parity` 锁**单节点**三条取消路径的归一；
//!   本套件锁**多节点 DAG** 上的全局守恒与非终态零残留。
//! - `workflow_run_report` 锁**无取消**的随机 DAG 报告自洽；本套件锁**带取消**的
//!   随机 DAG。
//! - `workflow_idempotency` 锁「同提交同键 / 改正文变键」；本套件锁**声明顺序无关**
//!   与**依赖/优先级/资源/种类**的内容敏感性。
//! - `config_bounds_contract` 锁 4 个固定越界点经 `open_with_config` 被拒；
//!   本套件锁 `from_parts` 的**随机完备性**与**零副作用面**。
//!
//! # 确定性纪律
//! 禁止依赖竞态、禁止依赖未加同步的 sleep 断言。凡在并发下本质不确定的量，一律
//! 改写为**在任意交错下都成立的不变量**（计数守恒 / 集合包含 / 终态集合），
//! **不得**放宽成「可能 A 也可能 B」。
//!
//! # loom 档
//! 本 target 在 `RUSTFLAGS="--cfg loom"` 下整体不编译：loom 档是模型检验专用档，
//! tokio 的 `cfg(loom)` 分支**禁用 IO driver**，任何驱动 tokio runtime 的集成测试
//! 在该档必然 panic（既有 37 个 target 同因，见 `src/store/hnsw.rs` 的
//! `loom_publish` 模块 doc「loom 档只能单跑本模块」）。本套件不含模型检验，故
//! 显式 gate 掉，避免在 loom 档制造与既有红同因的噪音失败。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![cfg(not(loom))]

mod backpressure;
mod cancel;
mod config;
mod contract_header;
mod errors;
mod idempotency;
mod ports;
mod read_port;
mod spans;
mod split_surface;
mod support;
mod timeout;
