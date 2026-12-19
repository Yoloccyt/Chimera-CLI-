use nexus_contracts::HarnessSpecError;
use thiserror::Error;

// ============================================================
// SpecLoaderError — spec 加载器错误类型（P4-W15.1.2）
// ============================================================

/// Spec 加载器错误 — TOML 解析/校验/auxiliary 严格检查失败时返回
///
/// # 错误分类
///
/// | 错误变体 | 含义 | 触发场景 |
/// |---------|------|---------|
/// | `IoError` | 文件读取失败 | load_from_path 文件不存在/无权限 |
/// | `TomlParseError` | TOML 解析失败 | 语法错误/字段类型不匹配 |
/// | `AuxiliarySerializeError` | auxiliary 序列化失败 | toml::Value → String 转换失败 |
/// | `ValidationFailed` | L0 校验失败 | HarnessSpec::validate() 返回 Err |
/// | `AuxiliaryParseError` | auxiliary 严格解析失败 | auxiliary 非 TOML 表格/字段类型错 |
/// | `MissingAcceptanceGates` | 强制门缺失 | auxiliary 缺 4 个强制门之一 |
/// | `EmptyAuxiliary` | auxiliary 为空 | spec 未定义 auxiliary 字段 |
#[derive(Debug, Error)]
pub enum SpecLoaderError {
    /// 文件读取失败（IO 错误）
    #[error("spec 文件读取失败: {0}")]
    IoError(#[from] std::io::Error),

    /// TOML 解析失败（语法错误或字段类型不匹配）
    #[error("TOML 解析失败: {0}")]
    TomlParseError(#[from] toml::de::Error),

    /// spec 输入超过固定字节预算。
    #[error("spec 输入过大: {actual} 字节，上限 {max} 字节（1 MiB）")]
    SpecTooLarge {
        /// 实际输入字节数。
        actual: usize,
        /// 允许的最大字节数。
        max: usize,
    },

    /// auxiliary 序列化失败（toml::Value → String 转换异常）
    #[error("auxiliary 序列化为 TOML 字符串失败: {0}")]
    AuxiliarySerializeError(#[from] toml::ser::Error),

    /// L0 校验失败（HarnessSpec::validate() 返回错误）
    ///
    /// WHY 包装而非转换: 保留原始 HarnessSpecError 供调用方匹配具体变体
    /// （如 ImmutableSurfaceViolation 用于安全审计）
    #[error("spec 校验失败: {0}")]
    ValidationFailed(HarnessSpecError),

    /// auxiliary 严格解析失败（非 TOML 表格或字段类型错误）
    #[error("auxiliary 严格解析失败: {reason}")]
    AuxiliaryParseError {
        /// 错误原因描述
        reason: String,
    },

    /// auxiliary 缺失强制 acceptance_gates 门
    ///
    /// 设计文档 §7.2 规定 auxiliary.acceptance_gates 必须包含 4 个强制门:
    /// - "tests_pass"
    /// - "bench_no_regression"
    /// - "invariants_clean"
    /// - "redline_scan_clean"
    #[error("auxiliary.acceptance_gates 缺失强制门: {missing:?}")]
    MissingAcceptanceGates {
        /// 缺失的强制门列表
        missing: Vec<String>,
    },

    /// auxiliary 字段为空（spec 未定义 [auxiliary] 段）
    ///
    /// WHY 单独错误: 设计文档 §7.2 要求所有 spec 必须定义 acceptance_gates，
    /// 未定义 auxiliary 段的 spec 无法通过严格校验
    #[error("auxiliary 字段为空（spec 必须定义 [auxiliary] 段与 acceptance_gates）")]
    EmptyAuxiliary,
}
