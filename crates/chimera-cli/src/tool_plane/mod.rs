//! L10 tool-plane adapters (providers + env configuration).
//!
//! The execution runtime itself lives in L7 `gqep-executor::tool_plane`; this
//! module only supplies concrete providers so L7 never depends on L10 crates.

pub mod config;
pub mod echo;
pub mod fs_tools;
// W-H（ADR-327）：Hook 审计链装饰器（nexus-hook L9 复活面）——`hooks` feature
// 门控（默认 off：默认构建零装配符号，config 数据段无条件存在）
#[cfg(feature = "hooks")]
pub mod hooked_provider;
pub mod mcp;
pub mod mcp_connect;
pub mod process;
pub mod sandbox_owner;
pub mod unified_adapter;

pub use config::{ToolPlaneConfig, ToolPlaneMode};
pub use echo::EchoToolProvider;
pub use fs_tools::FsToolsProvider;
pub use mcp::McpToolProvider;
pub use mcp_connect::{assemble as assemble_mcp, FenceGate, McpPlane};
pub use process::ProcessToolProvider;
pub use sandbox_owner::{shared_sandbox_owner, SandboxOwner};
pub use unified_adapter::UnifiedExecutorAdapter;
