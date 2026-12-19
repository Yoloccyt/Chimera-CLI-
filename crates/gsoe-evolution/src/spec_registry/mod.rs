//! SpecRegistry — HarnessSpec 版本化注册表（P4-W15.2.1）
//!
//! 对应架构层: **L5 Knowledge**（gsoe-evolution）
//! 对应 ADR: **ADR-031**（Harness-as-Spec + omega-learner 边界）
//! 对应任务: **P4-W15.2.1**（复用 `EvolutionResult` 谱系机制作为 lineage 存储）
//!
//! # 核心职责
//!
//! 1. **版本化存储**: 以 `(name, version)` 为 key 存储多个版本的 HarnessSpec
//! 2. **谱系追踪**: 复用 `HarnessMeta.version` / `HarnessMeta.parent` 字段建立父子链
//! 3. **A/B 测试**: 维持 `active`（生产版本）与 `candidate`（候选版本）双轨
//! 4. **一键回滚**: 通过 parent 链回滚到前一版本
//! 5. **不可进化面守护**: register 时调用 `HarnessSpec::validate()` 拒绝任何不可进化面修改
//!
//! # 设计决策（WHY）
//!
//! - **复用 HarnessMeta 谱系字段**：HarnessSpec 的 `meta.version`（单调递增）与
//!   `meta.parent`（父版本号）已在 P4-W15.1.1 实现，SpecRegistry 直接使用这两个字段
//!   建立 lineage 链，无需重新发明谱系机制。这与设计文档 §7.2
//!   `[harness.meta] parent = 46` 一致
//!
//! - **双轨 active/candidate 而非覆盖**：A/B 测试要求同时保留两个版本以支持
//!   指标对比与一键回滚。`promote_candidate()` 提升 candidate 为 active，
//!   原 active 保留在 `specs` 表中可随时回滚
//!
//! - **immutable spec 禁止覆盖**：若已注册 spec 的 `meta.immutable = true`，
//!   禁止注册同名新版本。这是不可进化面的运行时守护（compile-time 守护由
//!   `HarnessSpec::validate()` 的 `ImmutableSurfaceViolation` 提供）
//!
//! - **SpecRegistryError 独立于 SpecLoaderError**：注册表错误语义不同
//!   （版本冲突/父版本缺失/无候选/无父版本可回滚），需要独立错误分类。
//!   仍实现 `std::error::Error` 供 anyhow 链式调用
//!
//! - **零状态初始化**：`SpecRegistry::new()` 创建空表，register 时填充。
//!   无需持久化文件 IO（持久化由上层 GsoeEvolutionEngine 负责）
//!
//! # 流程图
//!
//! ```text
//! HarnessSpec (version=5, parent=4)
//!     │
//!     ▼
//! SpecRegistry::register(spec)
//!     │
//!     ├──> spec.validate() ──> 不可进化面检查
//!     │                         ├── Ok ──> 继续
//!     │                         └── Err ──> 返回 ValidationFailed
//!     │
//!     ├──> 检查 parent 链存在性 ──> parent_version 必须已注册
//!     │
//!     ├──> 检查 immutable 覆盖 ──> 同名旧版本 immutable=true 禁止覆盖
//!     │
//!     ├──> 插入 specs[name][5] = spec
//!     │
//!     └──> 若 parent=None（初始版本）──> 设置 active[name] = 5
//! ```
//!
//! # 防注入保证（P4-W15.2.3）
//!
//! - register 仅接受已 validate 的 HarnessSpec，不解析 TOML
//! - 所有查询方法均 `&self`（不可变借用），无法修改注册表
//! - rollback / promote_candidate / set_candidate 为 `&mut self`，仅修改
//!   active/candidate 指针，不修改 spec 内容本身

mod error;
mod ops;
mod registry;
mod snapshot;
mod state;

// ============================================================
// 单元测试（P4-W15.2.1）
// ============================================================
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;

pub use error::SpecRegistryError;

use crate::ci_gate::CandidateCiEvidence;
use event_bus::EventBus;
use nexus_contracts::HarnessSpec;
use std::collections::HashMap;

// ============================================================
// SpecRegistry — 注册表主类型（P4-W15.2.1）
// ============================================================

#[derive(Clone)]
struct CandidateState {
    version: u32,
    evidence: CandidateCiEvidence,
    active_version: u32,
}

/// HarnessSpec 版本化注册表 — 维护 spec 的版本谱系与 A/B 测试状态
///
/// # 设计
///
/// - **三级索引**:
///   - `specs: HashMap<name, HashMap<version, HarnessSpec>>` — 按 (name, version) 存储
///   - `active: HashMap<name, version>` — 当前生产版本
///   - `candidates: HashMap<name, CandidateState>` — 候选版本、CI 证据与 active 基线
///
/// - **谱系复用**: 直接使用 `HarnessMeta.version` + `HarnessMeta.parent`
///   字段作为谱系链，SpecRegistry 不重新发明版本号机制
///
/// - **append-only 谱系**: 一旦 spec 注册，`specs` 表中条目不可修改
///   （仅 active/candidate 指针可变），保证审计可追溯
///
/// # 示例
///
/// ## 注册初始 spec 并查询
///
/// ```
/// use gsoe_evolution::spec_registry::{SpecRegistry, SpecRegistryError};
/// use nexus_contracts::HarnessSpec;
/// # use nexus_contracts::{HarnessMeta, RetryPolicy};
/// #
/// # fn make_spec(name: &str, version: u32, parent: Option<u32>) -> HarnessSpec {
/// #     HarnessSpec {
/// #         meta: HarnessMeta {
/// #             name: name.to_string(),
/// #             version,
/// #             immutable: false,
/// #             parent,
/// #             task_type: None,
/// #         },
/// #         contracts: vec![],
/// #         hops: vec![],
/// #         retry: RetryPolicy::default(),
/// #         auxiliary: Some(
/// #             "acceptance_gates = [\"tests_pass\", \"bench_no_regression\", \"invariants_clean\", \"redline_scan_clean\"]".to_string(),
/// #         ),
/// #     }
/// # }
///
/// let mut registry = SpecRegistry::new();
///
/// // 注册初始版本
/// let v1 = make_spec("quest-parse", 1, None);
/// registry.register(v1)?;
///
/// // 查询激活版本
/// let active = registry.get_active("quest-parse").expect("应有激活版本");
/// assert_eq!(active.meta.version, 1);
/// # Ok::<(), SpecRegistryError>(())
/// ```
pub struct SpecRegistry {
    /// 按 (name, version) 索引的 spec 存储（append-only）
    specs: HashMap<String, HashMap<u32, HarnessSpec>>,
    /// 按 name 索引的当前激活版本号
    active: HashMap<String, u32>,
    /// 按 name 索引的候选版本、真实 CI 证据与设置时 active 基线。
    candidates: HashMap<String, CandidateState>,
    /// D-07: (name, version) → 注册来源 — 快照持久化用侧表。
    ///
    /// WHY 独立存储:`register_with_source` 的 source 仅用于事件负载,不写入
    /// spec 本体(append-only 不可变);快照要求来源可持久化,故平行记录。
    sources: HashMap<(String, u32), String>,
    /// P5.2.3: 可选的 EventBus 连接,用于在注册成功后发布 SpecRegistered 事件
    ///
    /// WHY Option<EventBus>:保持向后兼容(P4-W15.2.1 既有测试用 new() 创建
    /// 无 bus 的注册表)。需要发布事件的调用方使用 with_event_bus(bus)。
    event_bus: Option<EventBus>,
}
