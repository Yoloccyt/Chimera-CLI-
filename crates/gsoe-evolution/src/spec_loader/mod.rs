//! HarnessSpec 加载器 — TOML 反序列化 + 字段校验 + 不可进化面检查（P4-W15.1.2）
//!
//! 对应架构层: **L5 Knowledge**（gsoe-evolution）
//! 对应 ADR: **ADR-031**（Harness-as-Spec + omega-learner 边界）
//! 对应任务: **P4-W15.1.2**（spec 加载器实现）
//!
//! # 核心职责
//!
//! 1. **TOML 反序列化**: 解析 TOML 格式 HarnessSpec 文件（设计文档 §7.2 完整 DSL）
//! 2. **字段校验**: 调用 `HarnessSpec::validate()` 执行 L0 校验规则
//! 3. **不可进化面检查**: 通过 validate() 拒绝任何试图修改不可进化面的 spec
//! 4. **严格 acceptance_gates 校验**: 解析 auxiliary 字段，验证 4 个强制门全部存在
//! 5. **防注入保证**: 所有方法返回 `&HarnessSpec`（不可变），不暴露写路径
//!
//! # 设计决策（WHY）
//!
//! - **中间结构 `HarnessSpecToml`**: TOML 文件中 `[auxiliary]` 是子表，但 L0
//!   `HarnessSpec.auxiliary: Option<String>` 存储为原始字符串（ADR-033 禁止
//!   L0 依赖 serde_json）。SpecLoader 先用 `toml::Value` 捕获 auxiliary 子表，
//!   再序列化为 TOML 字符串赋给 HarnessSpec.auxiliary
//!
//! - **严格校验在 L5**: L0 validate() 仅做子串匹配（无法解析 JSON/TOML），
//!   L5 SpecLoader 解析 auxiliary 字段并严格验证 acceptance_gates 数组
//!   包含全部 4 个强制门（设计文档 §7.2）
//!
//! - **错误分类独立**: `SpecLoaderError` 独立于 `GsoeError`，因 spec 加载
//!   有专属错误分类（IO/TOML 解析/校验/auxiliary 解析），与进化引擎错误
//!   语义不同。仍实现 `std::error::Error` 供 anyhow 链式调用
//!
//! - **零状态 struct**: `SpecLoader` 为单元结构体（stateless），所有方法
//!   为关联函数。理由: spec 加载是无副作用操作，无需持有状态
//!
//! # 流程图
//!
//! ```text
//! TOML 文本/文件
//!     │
//!     ▼
//! toml::from_str → HarnessSpecToml（中间结构，auxiliary: toml::Value）
//!     │
//!     ▼
//! HarnessSpecToml::to_harness_spec() → HarnessSpec（auxiliary: String）
//!     │
//!     ▼
//! HarnessSpec::validate() → 不可进化面 + 字段引用 + hop 完整性 + 子串匹配
//!     │
//!     ▼
//! SpecLoader::strict_check_auxiliary() → 严格 acceptance_gates 校验
//!     │
//!     ▼
//! Ok(HarnessSpec) / Err(SpecLoaderError)
//! ```
//!
//! # 防注入保证（P4-W15.1.4 铺垫）
//!
//! - 所有 `load_*` 方法返回 `Result<HarnessSpec, SpecLoaderError>`，不写文件
//! - `HarnessSpec` 方法均为 `&self`（不可变借用），无法通过 spec API 注入路径
//! - TOML 反序列化只解析声明字段，忽略未知字段（`deny_unknown_fields` 未启用，
//!   容错性优先；未知字段不影响 validate() 的不可进化面检查）

mod error;
mod loader;
mod strict;
mod toml;

pub use error::SpecLoaderError;
pub use loader::SpecLoader;

/// HarnessSpec 输入的最大字节数（含文件与内存字符串入口）。
pub const MAX_SPEC_BYTES: usize = 1024 * 1024;
