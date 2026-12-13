use super::SpecRegistry;
use crate::error::GsoeError;
use nexus_contracts::HarnessSpecError;
use thiserror::Error;

// ============================================================
// SpecRegistryError — 注册表错误类型（P4-W15.2.1）
// ============================================================

/// SpecRegistry 错误 — 版本冲突/父版本缺失/无激活版本等注册表操作失败
///
/// # 错误分类
///
/// | 错误变体 | 含义 | 触发场景 |
/// |---------|------|---------|
/// | `VersionConflict` | 版本冲突 | register 时 (name, version) 已存在 |
/// | `SpecNotFound` | spec 不存在 | get/get_active 时 name 或 version 不存在 |
/// | `ParentMissing` | 父版本缺失 | register 时 parent 版本未注册 |
/// | `NoActiveVersion` | 无激活版本 | get_active 时 name 未注册任何 active |
/// | `NoCandidate` | 无候选版本 | promote_candidate 时未设置 candidate |
/// | `NoParentToRollback` | 无父版本可回滚 | rollback 时 active 版本无 parent |
/// | `ImmutableSpecOverwrite` | 不可进化面覆盖 | register 时同名旧版本 immutable=true |
/// | `ValidationFailed` | spec 校验失败 | register 时 validate() 返回错误 |
#[derive(Debug, Error)]
pub enum SpecRegistryError {
    /// 版本冲突 — (name, version) 已存在
    #[error("spec 版本冲突: name={name} version={version} 已存在")]
    VersionConflict {
        /// 冲突的 spec 名称
        name: String,
        /// 冲突的版本号
        version: u32,
    },

    /// 同名 spec 只允许一个根版本。
    #[error("spec 已存在根版本，禁止第二个根: name={name}")]
    MultipleRoot {
        /// spec 名称。
        name: String,
    },

    /// 新版本必须大于同名 spec 已注册的最大版本。
    #[error("spec 版本必须单调递增: name={name} version={version} max_existing={max_existing}")]
    NonMonotonicVersion {
        /// spec 名称。
        name: String,
        /// 尝试注册的版本。
        version: u32,
        /// 已注册的最大版本。
        max_existing: u32,
    },

    /// registry 入口复用 loader 的严格 auxiliary 校验。
    #[error("spec auxiliary 严格校验失败: {reason}")]
    InvalidAuxiliary {
        /// 严格校验失败原因。
        reason: String,
    },

    /// spec 不存在 — 查询的 name/version 未注册
    #[error("spec 不存在: name={name} version={version}")]
    SpecNotFound {
        /// 查询的 spec 名称
        name: String,
        /// 查询的版本号
        version: u32,
    },

    /// 父版本缺失 — register 时 parent 指向未注册的版本
    ///
    /// WHY 单独错误: 谱系完整性要求 parent 必须已注册，
    /// 否则 lineage 链断裂，rollback 无法工作
    #[error("父版本缺失: name={name} parent={parent}（需先注册 parent 版本）")]
    ParentMissing {
        /// spec 名称
        name: String,
        /// 缺失的父版本号
        parent: u32,
    },

    /// 无激活版本 — get_active 时 name 未注册任何 active
    #[error("无激活版本: name={name}（需先 register 初始版本或 promote_candidate）")]
    NoActiveVersion {
        /// 查询的 spec 名称
        name: String,
    },

    /// 无候选版本 — promote_candidate 时未设置 candidate
    #[error("无候选版本: name={name}（需先 set_candidate 设置候选）")]
    NoCandidate {
        /// 查询的 spec 名称
        name: String,
    },

    /// 无父版本可回滚 — rollback 时 active 版本无 parent
    ///
    /// WHY: 初始版本（version=1, parent=None）无父版本可回滚
    #[error("无父版本可回滚: name={name} current={current}（已是初始版本）")]
    NoParentToRollback {
        /// spec 名称
        name: String,
        /// 当前 active 版本号
        current: u32,
    },

    /// 不可进化面覆盖 — 同名旧版本 immutable=true，禁止注册新版本
    ///
    /// WHY 设计文档 §7.2 不可进化面守护: immutable spec 代表硬编码规则
    /// （如 13 条红线 + Critical 清单），不允许被新版本覆盖
    #[error("不可进化面 spec 不可覆盖: name={name}（旧版本标记 immutable=true）")]
    ImmutableSpecOverwrite {
        /// 不可进化的 spec 名称
        name: String,
    },

    /// spec 校验失败 — register 时 validate() 返回错误
    ///
    /// WHY 包装而非转换: 保留原始 HarnessSpecError 供调用方匹配具体变体
    /// （如 ImmutableSurfaceViolation 用于安全审计）
    #[error("spec 校验失败: {0}")]
    ValidationFailed(#[from] HarnessSpecError),

    /// 直接注册入口的规范序列化超过统一字节预算。
    #[error("spec 规范序列化超过 {max} 字节预算: {actual}")]
    SerializedSpecTooLarge {
        /// 实际序列化字节数。
        actual: usize,
        /// 允许的最大字节数。
        max: usize,
    },

    /// 规范序列化失败。
    #[error("spec 规范序列化失败: {0}")]
    SerializationFailed(#[from] toml::ser::Error),

    /// 候选必须严格新于 active 且位于 active 的后代链上。
    #[error("候选不是 active 的后代: name={name} candidate={candidate} active={active}")]
    CandidateNotDescendant {
        /// spec 名称。
        name: String,
        /// 候选版本。
        candidate: u32,
        /// 当前 active 版本。
        active: u32,
    },

    /// 候选 CI 证据与 spec、隔离产物或工作树不再匹配。
    #[error("候选 CI 证据不匹配: name={name} version={version}: {reason}")]
    CandidateEvidenceMismatch {
        /// spec 名称。
        name: String,
        /// 候选版本。
        version: u32,
        /// 不匹配原因。
        reason: String,
    },

    /// 内部不变式违反 — 注册表内部数据结构不一致
    ///
    /// WHY 独立变体: 这些场景理论上不可能发生（由 register 的不变式保证），
    /// 但为避免生产代码 panic，使用 Result 传播而非 .expect()。
    /// 若此错误触发，说明存在 bug（如 specs 表与 active 指针不一致）。
    #[error("内部不变式违反: {invariant}（name={name}, version={version}）")]
    InternalInvariant {
        /// 被违反的不变式描述
        invariant: String,
        /// 相关 spec 名称
        name: String,
        /// 相关版本号
        version: u32,
    },
}

impl SpecRegistry {
    /// 将 SpecRegistryError 转换为 GsoeError(P5.2.3 强化:不可进化面违反映射)
    ///
    /// P5.2.3 增强:三层不可进化面守护的第三层(runtime-channel-B),
    /// 将以下 SpecRegistryError 变体映射为 `GsoeError::ImmutableSurfaceViolated`,
    /// 供通道 B 否决路径统一处理:
    /// - `ImmutableSpecOverwrite`:同名旧版本 immutable=true
    /// - `ValidationFailed(ImmutableSurfaceViolation)`:spec 触碰不可进化面资源
    /// - `ValidationFailed(ImmutableMetaNotMarked)`:不可进化面 spec 未标记 immutable=true
    ///
    /// 其他 SpecRegistryError(VersionConflict / ParentMissing / SpecNotFound 等)
    /// 仍归类为 `GsoeError::ConfigError`,这些与不可进化面无关。
    pub fn into_gsoe_error(err: SpecRegistryError) -> GsoeError {
        match err {
            SpecRegistryError::ImmutableSpecOverwrite { name } => {
                GsoeError::ImmutableSurfaceViolated {
                    reason: format!("spec '{}' 同名旧版本 immutable=true,不允许注册新版本", name),
                }
            }
            SpecRegistryError::ValidationFailed(HarnessSpecError::ImmutableSurfaceViolation {
                location,
                surface,
            }) => GsoeError::ImmutableSurfaceViolated {
                reason: format!(
                    "spec 触碰不可进化面: location={}, surface={}",
                    location,
                    surface.as_str()
                ),
            },
            SpecRegistryError::ValidationFailed(HarnessSpecError::ImmutableMetaNotMarked {
                name,
            }) => GsoeError::ImmutableSurfaceViolated {
                reason: format!("spec '{}' 在不可进化面清单中但未标记 immutable=true", name),
            },
            other => GsoeError::ConfigError {
                reason: other.to_string(),
            },
        }
    }
}
