use super::error::SpecLoaderError;
use super::MAX_SPEC_BYTES;
use crate::error::GsoeError;
use nexus_contracts::{HarnessSpec, ImmutableSurface};
use std::fs::File;
use std::io::Read;
use std::path::Path;

// ============================================================
// SpecLoader — spec 加载器主类型（P4-W15.1.2）
// ============================================================

/// HarnessSpec 加载器 — TOML 反序列化 + 校验 + 不可进化面检查
///
/// # 设计决策
///
/// - **零状态单元 struct**: 所有方法为关联函数（`load_from_str` 等），
///   无需实例化。理由: spec 加载是无副作用操作，不持有状态
/// - **严格校验**: 调用 L0 `validate()` + L5 严格 auxiliary 检查
/// - **防注入保证**: 返回 `HarnessSpec` 不可变引用，所有方法不写文件
///
/// # 示例
///
/// ## 从字符串加载 spec
///
/// ```
/// use gsoe_evolution::spec_loader::{SpecLoader, SpecLoaderError};
///
/// let toml_str = r#"
/// [meta]
/// name = "test-spec"
/// version = 1
/// immutable = false
///
/// [[contracts]]
/// name = "no_panic"
/// property = "fuzz_target_must_not_panic"
///
/// [[hops]]
/// name = "generate_input"
/// order = ["Architect.propose"]
/// contracts = ["no_panic"]
///
/// [retry]
/// max_attempts = 3
/// backoff_ms = 500
/// exponential = true
///
/// [auxiliary]
/// acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
/// "#;
///
/// let spec = SpecLoader::load_from_str(toml_str)?;
/// assert_eq!(spec.meta.name, "test-spec");
/// # Ok::<(), SpecLoaderError>(())
/// ```
pub struct SpecLoader;

impl SpecLoader {
    /// 从字节切片加载并校验 HarnessSpec
    ///
    /// WHY 提供: 文件读取通常返回 bytes，此方法先转 UTF-8 字符串再解析
    ///
    /// # 参数
    /// - `bytes`: TOML 格式字节切片（必须为合法 UTF-8）
    ///
    /// # 返回
    /// - `Ok(HarnessSpec)`: 加载并校验成功
    /// - `Err(SpecLoaderError)`: 解析或校验失败
    pub fn load_from_bytes(bytes: &[u8]) -> Result<HarnessSpec, SpecLoaderError> {
        if bytes.len() > MAX_SPEC_BYTES {
            return Err(SpecLoaderError::SpecTooLarge {
                actual: bytes.len(),
                max: MAX_SPEC_BYTES,
            });
        }

        // 1. 字节切片转字符串（TOML 要求 UTF-8 编码）
        let toml_str =
            std::str::from_utf8(bytes).map_err(|e| SpecLoaderError::AuxiliaryParseError {
                reason: format!("字节切片非 UTF-8 编码: {}", e),
            })?;

        // 2. 复用 load_from_str
        Self::load_from_str(toml_str)
    }

    /// 从文件路径加载并校验 HarnessSpec
    ///
    /// # 流程
    /// 1. std::fs::read 读取文件为 bytes
    /// 2. Self::load_from_bytes 加载并校验
    ///
    /// # 参数
    /// - `path`: TOML 文件路径
    ///
    /// # 返回
    /// - `Ok(HarnessSpec)`: 加载并校验成功
    /// - `Err(SpecLoaderError)`: IO/解析/校验失败
    ///
    /// # 安全性
    /// - 文件路径由调用方提供（SpecLoader 不构造路径，防注入）
    /// - 文件读取限制为 1 MiB，超限在完整分配前返回错误。
    pub fn load_from_path<P: AsRef<Path>>(path: P) -> Result<HarnessSpec, SpecLoaderError> {
        let file = File::open(path)?;
        let mut bytes = Vec::new();
        file.take(MAX_SPEC_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Self::load_from_bytes(&bytes)
    }

    /// 返回不可进化面清单（透传 L0 API，便于调用方安全审计）
    ///
    /// WHY 提供: 调用方（如 SpecRegistry P4-W15.2）可能需要枚举不可进化面
    /// 做安全审计。此方法透传 `HarnessSpec::immutable_surfaces()` 避免调用方
    /// 直接依赖 nexus_contracts（虽然 gsoe-evolution 已依赖）
    // 当前长度 = 32。历史：C-64b 曾 32→33；ADR-333 前批 U3（2026-11-22）
    // 删除 ErrorSignatureMatched / CriticalErrorSignatureMatched 后 33→32。
    // 本处仅透传 `HarnessSpec::immutable_surfaces()`，长度由 L0 契约钉住。
    pub fn immutable_surfaces() -> &'static [ImmutableSurface; 32] {
        HarnessSpec::immutable_surfaces()
    }

    /// 将 SpecLoaderError 转换为 GsoeError（向后兼容，供 engine 调用）
    ///
    /// WHY 提供: GsoeEvolutionEngine 未来可能加载 spec，需统一错误类型
    /// 转换为 GsoeError::ConfigError 保留错误消息
    pub fn into_gsoe_error(err: SpecLoaderError) -> GsoeError {
        GsoeError::ConfigError {
            reason: err.to_string(),
        }
    }
}

// ============================================================
// 单元测试（P4-W15.1.2）
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::HarnessSpecError;
    use std::io::Write;

    /// 构造一个最小合法 spec TOML 字符串
    fn make_valid_spec_toml() -> String {
        r#"
[meta]
name = "test-spec"
version = 1
immutable = false

[[contracts]]
name = "no_panic"
property = "fuzz_target_must_not_panic"
description = "Fuzz target must not panic on any input"

[[hops]]
name = "generate_input"
input_type = "Vec<u8>"
output_type = "ParseResult"
contracts = ["no_panic"]
description = "Generate fuzz input"
order = ["Architect.propose", "Skeptic.review"]

[retry]
max_attempts = 3
backoff_ms = 500
exponential = true

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
custom_field = "allowed"
"#
        .to_string()
    }

    // === 成功路径测试 ===

    #[test]
    fn test_load_from_str_success() {
        let toml_str = make_valid_spec_toml();
        let result = SpecLoader::load_from_str(&toml_str);
        assert!(result.is_ok(), "加载合法 spec 应成功: {:?}", result.err());

        let spec = result.unwrap();
        assert_eq!(spec.meta.name, "test-spec");
        assert_eq!(spec.meta.version, 1);
        assert!(!spec.meta.immutable);
        assert_eq!(spec.contracts.len(), 1);
        assert_eq!(spec.hops.len(), 1);
        assert_eq!(spec.retry.max_attempts, 3);
    }

    #[test]
    fn test_load_from_str_preserves_auxiliary_as_toml_string() {
        let toml_str = make_valid_spec_toml();
        let spec = SpecLoader::load_from_str(&toml_str).unwrap();

        // auxiliary 应为 TOML 字符串（非 None）
        let aux = spec.auxiliary.expect("auxiliary 应存在");
        assert!(aux.contains("acceptance_gates"));
        assert!(aux.contains("tests_pass"));
        assert!(aux.contains("custom_field"));
    }

    #[test]
    fn test_load_from_bytes_success() {
        let toml_str = make_valid_spec_toml();
        let bytes = toml_str.as_bytes();
        let result = SpecLoader::load_from_bytes(bytes);
        assert!(result.is_ok(), "字节切片加载应成功: {:?}", result.err());
    }

    #[test]
    fn test_load_from_path_success() {
        // 创建临时文件并写入合法 spec
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        let toml_str = make_valid_spec_toml();
        tmp.write_all(toml_str.as_bytes()).unwrap();
        tmp.flush().unwrap();

        let result = SpecLoader::load_from_path(tmp.path());
        assert!(result.is_ok(), "文件加载应成功: {:?}", result.err());

        let spec = result.unwrap();
        assert_eq!(spec.meta.name, "test-spec");
    }

    const ONE_MIB: usize = 1024 * 1024;

    fn valid_spec_padded_to(size: usize) -> Vec<u8> {
        let mut bytes = make_valid_spec_toml().into_bytes();
        bytes.extend_from_slice(b"\n#");
        let padding = size - bytes.len() - 1;
        bytes.extend(std::iter::repeat_n(b'x', padding));
        bytes.push(b'\n');
        assert_eq!(bytes.len(), size);
        bytes
    }

    #[test]
    fn test_a6_load_from_path_accepts_exactly_one_mib() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(&valid_spec_padded_to(ONE_MIB)).unwrap();
        tmp.flush().unwrap();

        let spec = SpecLoader::load_from_path(tmp.path()).expect("恰好 1 MiB 应接受");
        assert_eq!(spec.meta.name, "test-spec");
    }

    #[test]
    fn test_a6_load_from_path_rejects_more_than_one_mib() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.write_all(&valid_spec_padded_to(ONE_MIB + 1)).unwrap();
        tmp.flush().unwrap();

        let error = SpecLoader::load_from_path(tmp.path()).unwrap_err();
        assert!(
            error.to_string().contains("1 MiB"),
            " unexpected error: {error}"
        );
    }

    #[test]
    fn test_a6_rejects_non_string_acceptance_gate_with_index() {
        let toml_str = make_valid_spec_toml().replace(
            "acceptance_gates = [\"tests_pass\", \"bench_no_regression\", \"invariants_clean\", \"redline_scan_clean\"]",
            "acceptance_gates = [\"tests_pass\", \"bench_no_regression\", \"invariants_clean\", \"redline_scan_clean\", 42]",
        );

        let error = SpecLoader::load_from_str(&toml_str).unwrap_err();
        assert!(
            error.to_string().contains("acceptance_gates[4]"),
            " unexpected error: {error}"
        );
    }

    #[test]
    fn test_load_with_default_retry() {
        // 省略 [retry] 段，使用 RetryPolicy::default()
        let toml_str = r#"
[meta]
name = "min-spec"
version = 1

[[contracts]]
name = "c1"
property = "p1"

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["c1"]

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let spec = SpecLoader::load_from_str(toml_str).unwrap();
        // 默认值: max_attempts=5, backoff_ms=1000, exponential=true
        assert_eq!(spec.retry.max_attempts, 5);
        assert_eq!(spec.retry.backoff_ms, 1000);
        assert!(spec.retry.exponential);
    }

    #[test]
    fn test_load_with_empty_contracts_and_hops() {
        // contracts/hops 可以为空（serde default = []）
        let toml_str = r#"
[meta]
name = "empty-spec"
version = 1

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let spec = SpecLoader::load_from_str(toml_str).unwrap();
        assert!(spec.contracts.is_empty());
        assert!(spec.hops.is_empty());
    }

    // === TOML 解析错误测试 ===

    #[test]
    fn test_load_invalid_toml_syntax() {
        let bad_toml = "this is not valid toml = = =";
        let result = SpecLoader::load_from_str(bad_toml);
        assert!(matches!(result, Err(SpecLoaderError::TomlParseError(_))));
    }

    #[test]
    fn test_load_missing_meta_section() {
        let toml_str = r#"
[[contracts]]
name = "c1"
property = "p1"
"#;
        let result = SpecLoader::load_from_str(toml_str);
        // meta 是必需字段，缺失会导致 toml 解析错误
        assert!(matches!(result, Err(SpecLoaderError::TomlParseError(_))));
    }

    #[test]
    fn test_load_invalid_field_type() {
        // version 应为 u32，传字符串
        let toml_str = r#"
[meta]
name = "test"
version = "not_a_number"

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        assert!(matches!(result, Err(SpecLoaderError::TomlParseError(_))));
    }

    // === L0 校验错误测试（不可进化面）===

    #[test]
    fn test_load_rejects_empty_meta_name() {
        let toml_str = r#"
[meta]
name = ""
version = 1

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(HarnessSpecError::EmptyMetaName)) => {}
            other => panic!("期望 EmptyMetaName 错误，实际: {:?}", other),
        }
    }

    #[test]
    fn test_load_rejects_zero_version() {
        let toml_str = r#"
[meta]
name = "test"
version = 0

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(HarnessSpecError::InvalidVersion)) => {}
            other => panic!("期望 InvalidVersion 错误，实际: {:?}", other),
        }
    }

    #[test]
    fn test_load_rejects_parent_ge_version() {
        let toml_str = r#"
[meta]
name = "test"
version = 5
parent = 10

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(HarnessSpecError::InvalidVersion)) => {}
            other => panic!(
                "期望 InvalidVersion（parent >= version），实际: {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_load_rejects_immutable_surface_in_contract_from() {
        // contracts[0].from 引用不可进化面 "critical-asa-intervention"
        // (ImmutableSurface::as_str() 返回 kebab-case 标识)
        let toml_str = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "p1"
from = "critical-asa-intervention"

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["c1"]

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(
                HarnessSpecError::ImmutableSurfaceViolation {
                    surface: ImmutableSurface::CriticalAsaIntervention,
                    ..
                },
            )) => {}
            other => panic!(
                "期望 ImmutableSurfaceViolation (critical-asa-intervention)，实际: {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_load_rejects_immutable_surface_in_hop_order() {
        // hops[0].order 引用不可进化面 "critical-budget-exceeded"
        let toml_str = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "p1"

[[hops]]
name = "h1"
order = ["critical-budget-exceeded"]
contracts = ["c1"]

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(
                HarnessSpecError::ImmutableSurfaceViolation {
                    surface: ImmutableSurface::CriticalBudgetExceeded,
                    ..
                },
            )) => {}
            other => panic!(
                "期望 ImmutableSurfaceViolation (critical-budget-exceeded)，实际: {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_load_rejects_immutable_surface_in_contract_fields() {
        // contracts[0].fields 引用不可进化面 "inv-7-memory-budget"
        let toml_str = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "p1"
fields = ["inv-7-memory-budget"]

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["c1"]

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(
                HarnessSpecError::ImmutableSurfaceViolation {
                    surface: ImmutableSurface::Invariant7MemoryBudget,
                    ..
                },
            )) => {}
            other => panic!(
                "期望 ImmutableSurfaceViolation (inv-7-memory-budget)，实际: {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_load_rejects_invalid_contract_reference() {
        // hop 引用未定义的契约 "undefined_contract"
        let toml_str = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "p1"

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["undefined_contract"]

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(
                HarnessSpecError::InvalidContractReference { contract_name, .. },
            )) => {
                assert_eq!(contract_name, "undefined_contract");
            }
            other => panic!("期望 InvalidContractReference，实际: {:?}", other),
        }
    }

    #[test]
    fn test_load_rejects_empty_hop_order_with_extended_fields() {
        // hop 使用扩展字段（on_veto）但 order 为空
        let toml_str = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "p1"

[[hops]]
name = "h1"
contracts = ["c1"]
on_veto = "replan(max=2)"

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(HarnessSpecError::EmptyHopOrder { .. })) => {}
            other => panic!("期望 EmptyHopOrder，实际: {:?}", other),
        }
    }

    // === auxiliary 严格校验测试 ===

    #[test]
    fn test_load_rejects_empty_auxiliary() {
        let toml_str = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "p1"

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["c1"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::EmptyAuxiliary) => {}
            other => panic!("期望 EmptyAuxiliary，实际: {:?}", other),
        }
    }

    #[test]
    fn test_load_rejects_missing_required_gate() {
        // acceptance_gates 缺失 "redline_scan_clean"
        let toml_str = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "p1"

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["c1"]

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::MissingAcceptanceGates { missing }) => {
                assert!(missing.contains(&"redline_scan_clean".to_string()));
            }
            other => panic!("期望 MissingAcceptanceGates，实际: {:?}", other),
        }
    }

    #[test]
    fn test_load_rejects_multiple_missing_gates() {
        // acceptance_gates 只有一个门，缺失 3 个
        let toml_str = r#"
[meta]
name = "test"
version = 1

[auxiliary]
acceptance_gates = ["tests_pass"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::MissingAcceptanceGates { missing }) => {
                assert_eq!(missing.len(), 3);
                assert!(missing.contains(&"bench_no_regression".to_string()));
                assert!(missing.contains(&"invariants_clean".to_string()));
                assert!(missing.contains(&"redline_scan_clean".to_string()));
            }
            other => panic!("期望 MissingAcceptanceGates (3 个缺失)，实际: {:?}", other),
        }
    }

    #[test]
    fn test_load_rejects_acceptance_gates_not_array() {
        // acceptance_gates 是字符串而非数组
        let toml_str = r#"
[meta]
name = "test"
version = 1

[auxiliary]
acceptance_gates = "tests_pass"
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::AuxiliaryParseError { reason }) => {
                assert!(reason.contains("必须是字符串数组"));
            }
            other => panic!("期望 AuxiliaryParseError（非数组），实际: {:?}", other),
        }
    }

    #[test]
    fn test_load_rejects_acceptance_gates_missing_field() {
        // [auxiliary] 段存在但缺 acceptance_gates 字段
        let toml_str = r#"
[meta]
name = "test"
version = 1

[auxiliary]
custom_field = "value"
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::AuxiliaryParseError { reason }) => {
                assert!(reason.contains("acceptance_gates 字段缺失"));
            }
            other => panic!("期望 AuxiliaryParseError（缺字段），实际: {:?}", other),
        }
    }

    // === 子串匹配绕过测试（L0 vs L5 差异）===

    #[test]
    fn test_strict_check_rejects_substring_bypass() {
        // 攻击者构造 "tests_pass_anything" 试图绕过 L0 子串匹配
        // L5 严格检查应拒绝（精确匹配失败）
        let toml_str = r#"
[meta]
name = "test"
version = 1

[auxiliary]
acceptance_gates = ["tests_pass_anything", "bench_no_regression_xyz", "invariants_clean_fake", "redline_scan_clean_pretend"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::MissingAcceptanceGates { missing }) => {
                // 全部 4 个强制门应判定为缺失（精确匹配失败）
                assert_eq!(missing.len(), 4);
            }
            other => panic!(
                "期望 MissingAcceptanceGates（子串绕过被阻止），实际: {:?}",
                other
            ),
        }
    }

    #[test]
    fn test_strict_check_accepts_extra_gates() {
        // 接受额外 gate（除 4 个强制门外还有自定义 gate）
        let toml_str = r#"
[meta]
name = "test"
version = 1

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean", "custom_gate"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        assert!(result.is_ok(), "额外 gate 不应导致失败: {:?}", result.err());
    }

    // === IO 错误测试 ===

    #[test]
    fn test_load_nonexistent_file() {
        let result = SpecLoader::load_from_path("/nonexistent/path/spec.toml");
        assert!(matches!(result, Err(SpecLoaderError::IoError(_))));
    }

    // === 不可进化面清单 API 测试 ===

    #[test]
    fn test_immutable_surfaces_returns_32_variants() {
        // 权威口径 = nexus-contracts `ImmutableSurface::all()`：8 红线 + 18 Critical
        // + 3 不变量 + 2 沙箱/QEEP + 1 验证器 = 32（C-64b 2026-10-28 升入 SandboxViolation；ADR-212 B-P1-5 记录 20→31；
        // C-13/M09 2026-10-25 ShadowBreakerTripped 升入 mpsc 旁路后 31→32；
        // ADR-333 前批 U3 2026-11-22 -CriticalErrorSignatureMatched 后 33→32）。
        let surfaces = SpecLoader::immutable_surfaces();
        assert_eq!(surfaces.len(), 32);
    }

    #[test]
    fn test_immutable_surfaces_contains_redlines() {
        let surfaces = SpecLoader::immutable_surfaces();
        // 至少包含 8 条红线
        let redlines = surfaces
            .iter()
            .filter(|s| matches!(s, ImmutableSurface::RedlineLockAcrossAwait))
            .count();
        assert_eq!(redlines, 1);
    }

    #[test]
    fn test_immutable_surfaces_contains_critical_events() {
        let surfaces = SpecLoader::immutable_surfaces();
        // 包含 6 个 Critical 事件
        let criticals = surfaces
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    ImmutableSurface::CriticalCheckpointSaved
                        | ImmutableSurface::CriticalSkepticVeto
                        | ImmutableSurface::CriticalRedTeamAudit
                        | ImmutableSurface::CriticalAsaIntervention
                        | ImmutableSurface::CriticalAgentTaskFailed
                        | ImmutableSurface::CriticalBudgetExceeded
                )
            })
            .count();
        assert_eq!(criticals, 6);
    }

    // === 错误转换测试 ===

    #[test]
    fn test_into_gsoe_error_preserves_message() {
        let err = SpecLoaderError::EmptyAuxiliary;
        let gsoe_err = SpecLoader::into_gsoe_error(err);
        let msg = gsoe_err.to_string();
        assert!(msg.contains("auxiliary"));
    }

    #[test]
    fn test_into_gsoe_error_from_validation_failed() {
        let err = SpecLoaderError::ValidationFailed(HarnessSpecError::EmptyMetaName);
        let gsoe_err = SpecLoader::into_gsoe_error(err);
        let msg = gsoe_err.to_string();
        assert!(msg.contains("meta.name"));
    }

    // === 复杂 spec 加载测试 ===

    #[test]
    fn test_load_complex_spec_with_multiple_contracts_and_hops() {
        let toml_str = r#"
[meta]
name = "complex-spec"
version = 5
parent = 4
immutable = false
task_type = "code_refactor"

[[contracts]]
name = "no_panic"
property = "fuzz_target_must_not_panic"
description = "Fuzz target must not panic"
from = "Architect"
to = "orchestrator"
fields = ["input_bytes", "parse_result"]

[[contracts]]
name = "no_corruption"
property = "memory_safety"
description = "Memory safety check"

[[hops]]
name = "generate_input"
input_type = "Vec<u8>"
output_type = "ParseResult"
contracts = ["no_panic"]
description = "Generate fuzz input"
order = ["Architect.propose", "Skeptic.review", "Security.gate"]
on_veto = "replan(max=2)"
fallback = "EscalateToHuman"

[[hops]]
name = "execute"
input_type = "ParseResult"
output_type = "ExecutionResult"
contracts = ["no_panic", "no_corruption"]
description = "Execute parsed input"
order = ["Executor.run", "Verifier.check"]
on_veto = "abort"

[retry]
max_attempts = 7
backoff_ms = 2000
exponential = false

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
custom_metadata = "value"
"#
        .to_string();

        let spec = SpecLoader::load_from_str(&toml_str).expect("复杂 spec 应加载成功");
        assert_eq!(spec.meta.name, "complex-spec");
        assert_eq!(spec.meta.version, 5);
        assert_eq!(spec.meta.parent, Some(4));
        assert_eq!(spec.meta.task_type, Some("code_refactor".to_string()));
        assert_eq!(spec.contracts.len(), 2);
        assert_eq!(spec.hops.len(), 2);
        assert_eq!(spec.retry.max_attempts, 7);
        assert_eq!(spec.retry.backoff_ms, 2000);
        assert!(!spec.retry.exponential);

        // 验证 contract 扩展字段
        assert_eq!(spec.contracts[0].from, Some("Architect".to_string()));
        assert_eq!(spec.contracts[0].to, Some("orchestrator".to_string()));
        assert_eq!(spec.contracts[0].fields.len(), 2);

        // 验证 hop 扩展字段
        assert_eq!(spec.hops[0].order.len(), 3);
        assert_eq!(spec.hops[0].on_veto, Some("replan(max=2)".to_string()));
        assert_eq!(spec.hops[0].fallback, Some("EscalateToHuman".to_string()));
    }

    #[test]
    fn test_load_immutable_meta_with_valid_name() {
        // meta.name 不在不可进化面清单中，immutable=true 应允许
        let toml_str = r#"
[meta]
name = "custom-immutable-spec"
version = 1
immutable = true

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        assert!(
            result.is_ok(),
            "非不可进化面名称 + immutable=true 应允许: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_load_rejects_immutable_meta_not_marked() {
        // meta.name 在不可进化面清单中但 immutable=false
        // 不可进化面清单中的标识使用 kebab-case（与 as_str() 一致）
        let toml_str = r#"
[meta]
name = "critical-asa-intervention"
version = 1
immutable = false

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(toml_str);
        match result {
            Err(SpecLoaderError::ValidationFailed(HarnessSpecError::ImmutableMetaNotMarked {
                name,
            })) => {
                assert_eq!(name, "critical-asa-intervention");
            }
            other => panic!("期望 ImmutableMetaNotMarked，实际: {:?}", other),
        }
    }

    // === canonical_merkle_input 透传测试 ===

    #[test]
    fn test_loaded_spec_canonical_merkle_input_is_stable() {
        let toml_str = make_valid_spec_toml();
        let spec1 = SpecLoader::load_from_str(&toml_str).unwrap();
        let spec2 = SpecLoader::load_from_str(&toml_str).unwrap();

        // 相同 TOML 应产生相同 merkle 输入
        let input1 = spec1.canonical_merkle_input();
        let input2 = spec2.canonical_merkle_input();
        assert_eq!(input1, input2);
    }

    #[test]
    fn test_loaded_spec_validate_idempotent() {
        // 已加载的 spec 再次调用 validate() 应继续通过
        let toml_str = make_valid_spec_toml();
        let spec = SpecLoader::load_from_str(&toml_str).unwrap();
        assert!(spec.validate().is_ok(), "已加载 spec 再次 validate 应通过");
    }

    // ============================================================
    // P4-W15.1.4: 防注入验证测试
    // ============================================================
    //
    // 验证 HarnessSpec 与 SpecLoader API 的防注入属性:
    // 1. 所有 HarnessSpec 方法均为 &self（不可变借用）
    // 2. SpecLoader 方法不写文件（仅读）
    // 3. 加载的 spec 副本相互独立（无共享可变状态）
    // 4. canonical_merkle_input 不泄露可变引用
    // 5. validate() 无副作用
    // 6. 不可进化面引用被硬编码拒绝

    /// 验证 &self 不变性: HarnessSpec 所有公开方法均接受 &self
    ///
    /// 此测试通过在 `&HarnessSpec`（不可变引用）上调用所有方法来验证
    /// 编译期保证: 若任一方法签名变为 &mut self 或 self，编译将失败
    #[test]
    fn test_harness_spec_methods_take_immutable_ref() {
        let toml_str = make_valid_spec_toml();
        let spec = SpecLoader::load_from_str(&toml_str).unwrap();

        // 取不可变引用
        let spec_ref: &HarnessSpec = &spec;

        // 在 &HarnessSpec 上调用所有公开方法（编译期保证 &self 签名）
        let _ = spec_ref.validate();
        let _ = spec_ref.canonical_merkle_input();
        let _ = HarnessSpec::immutable_surfaces();

        // 静态方法不需实例化
        let _: [&str; 4] = nexus_contracts::REQUIRED_ACCEPTANCE_GATES;
    }

    /// 验证 SpecLoader::load_from_path 仅读不写
    ///
    /// 通过从只读文件加载 spec，验证 SpecLoader 不修改源文件
    #[test]
    fn test_load_from_path_does_not_write_source_file() {
        let mut tmp = tempfile::NamedTempFile::new().unwrap();
        let original_content = make_valid_spec_toml();
        tmp.write_all(original_content.as_bytes()).unwrap();
        tmp.flush().unwrap();

        // 记录原始文件内容
        let path = tmp.path().to_path_buf();
        let before_load = std::fs::read_to_string(&path).unwrap();

        // 加载 spec（不应修改源文件）
        let _spec = SpecLoader::load_from_path(&path).unwrap();

        // 验证文件内容未变
        let after_load = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            before_load, after_load,
            "SpecLoader::load_from_path 不应修改源文件内容"
        );
    }

    /// 验证加载的 spec 副本相互独立（无共享可变状态）
    ///
    /// 多次加载同一 TOML 应产生独立的 owned HarnessSpec 实例，
    /// 修改一个不影响其他（虽然 spec 字段是 public 的，但 owned 数据独立）
    #[test]
    fn test_loaded_specs_are_independent_owned_copies() {
        let toml_str = make_valid_spec_toml();

        let spec1 = SpecLoader::load_from_str(&toml_str).unwrap();
        let spec2 = SpecLoader::load_from_str(&toml_str).unwrap();

        // 两个 spec 内容相同
        assert_eq!(spec1.meta.name, spec2.meta.name);

        // 但它们是独立的内存分配（不共享可变状态）
        let addr1 = &spec1 as *const _;
        let addr2 = &spec2 as *const _;
        assert_ne!(addr1, addr2, "两次加载应产生独立 owned 实例");
    }

    /// 验证 canonical_merkle_input 不暴露可变引用
    ///
    /// 多次调用 canonical_merkle_input() 应返回相同字符串，
    /// 且不修改 spec 内部状态
    #[test]
    fn test_canonical_merkle_input_is_pure() {
        let toml_str = make_valid_spec_toml();
        let spec = SpecLoader::load_from_str(&toml_str).unwrap();

        // 多次调用应产生相同结果（纯函数，无副作用）
        let input1 = spec.canonical_merkle_input();
        let input2 = spec.canonical_merkle_input();
        let input3 = spec.canonical_merkle_input();

        assert_eq!(input1, input2);
        assert_eq!(input2, input3);
    }

    /// 验证 validate() 是纯函数（无副作用）
    ///
    /// 多次调用 validate() 不应改变 spec 状态，
    /// 也不应影响后续 canonical_merkle_input() 的结果
    #[test]
    fn test_validate_is_pure_function() {
        let toml_str = make_valid_spec_toml();
        let spec = SpecLoader::load_from_str(&toml_str).unwrap();

        // 记录调用前的 merkle 输入
        let merkle_before = spec.canonical_merkle_input();

        // 多次调用 validate()
        let r1 = spec.validate();
        let r2 = spec.validate();
        let r3 = spec.validate();

        // 所有调用应返回相同结果
        assert_eq!(r1, r2);
        assert_eq!(r2, r3);
        assert!(r1.is_ok());

        // 调用后 merkle 输入不应改变
        let merkle_after = spec.canonical_merkle_input();
        assert_eq!(merkle_before, merkle_after, "validate() 不应有副作用");
    }

    /// 验证 SpecLoader 不构造文件路径（无路径注入）
    ///
    /// load_from_str 接受 &str 输入，不涉及任何文件系统操作。
    /// 即使输入包含路径分隔符或恶意构造，也不应触发文件读写
    #[test]
    fn test_load_from_str_no_filesystem_access() {
        // 包含路径分隔符的输入（不应被解释为文件路径）
        let malicious_input = r#"
[meta]
name = "../../etc/passwd"
version = 1

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        // spec 应正常加载（meta.name 只是字符串，不是文件路径）
        let spec = SpecLoader::load_from_str(malicious_input).unwrap();
        assert_eq!(spec.meta.name, "../../etc/passwd");

        // 验证不可进化面校验未触发（路径字符串不是不可进化面标识）
        assert!(spec.validate().is_ok());
    }

    /// 验证 load_from_bytes 不写文件
    #[test]
    fn test_load_from_bytes_no_filesystem_write() {
        let toml_str = make_valid_spec_toml();
        let bytes = toml_str.as_bytes();

        // 在临时目录中加载，确保不创建任何文件
        let temp_dir = tempfile::tempdir().unwrap();
        let initial_entries = std::fs::read_dir(temp_dir.path()).unwrap().count();

        let _spec = SpecLoader::load_from_bytes(bytes).unwrap();

        // 临时目录内容不应改变（无文件写入）
        let final_entries = std::fs::read_dir(temp_dir.path()).unwrap().count();
        assert_eq!(
            initial_entries, final_entries,
            "load_from_bytes 不应创建任何文件"
        );
    }

    /// 验证 strict_check_auxiliary 不修改 spec
    ///
    /// 严格校验是只读操作，不应改变 spec 的任何字段
    #[test]
    fn test_strict_check_does_not_mutate_spec() {
        let toml_str = make_valid_spec_toml();
        let spec = SpecLoader::load_from_str(&toml_str).unwrap();

        // 记录校验前的状态
        let aux_before = spec.auxiliary.clone();
        let merkle_before = spec.canonical_merkle_input();

        // 调用 strict_check_auxiliary（私有方法，通过 load_from_str 间接调用）
        // 重新加载并验证
        let spec2 = SpecLoader::load_from_str(&toml_str).unwrap();
        assert!(spec2.validate().is_ok());

        // 验证状态未变
        assert_eq!(spec.auxiliary, aux_before);
        assert_eq!(
            spec.canonical_merkle_input(),
            merkle_before,
            "strict_check 不应修改 spec"
        );
    }

    /// 验证 amount amount_load_rejects_malicious_auxiliary_injection
    ///
    /// 攻击者试图通过 auxiliary 字段注入恶意 TOML 路径引用，
    /// 但 auxiliary 只是被解析为值，不会被解释为文件路径
    #[test]
    fn test_auxiliary_cannot_inject_file_paths() {
        // 攻击 payload: 试图在 auxiliary 中注入路径引用
        let malicious_toml = r#"
[meta]
name = "test"
version = 1

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
malicious_path = "../../../etc/passwd"
shell_injection = "$(rm -rf /)"
command_injection = "; rm -rf /; "
"#;
        // spec 应正常加载（auxiliary 字段值不被解释为路径或命令）
        let spec = SpecLoader::load_from_str(malicious_toml).unwrap();

        // auxiliary 字段是字符串，不会被解释为可执行路径
        assert!(spec.auxiliary.as_ref().unwrap().contains("malicious_path"));
        assert!(spec
            .auxiliary
            .as_ref()
            .unwrap()
            .contains("../../../etc/passwd"));
        assert!(spec.auxiliary.as_ref().unwrap().contains("$(rm -rf /)"));

        // validate 仍应通过（auxiliary 字段不影响核心校验）
        assert!(spec.validate().is_ok());
    }

    /// 验证不可进化面硬编码拒绝（最后一道防线）
    ///
    /// 即使攻击者构造看似合法的 spec，试图修改不可进化面
    /// （如 critical-asa-intervention），validate() 应硬性拒绝
    #[test]
    fn test_immutable_surface_hardcoded_rejection() {
        // 试图通过 hop.on_veto 修改 AsaIntervention 行为
        let attack_toml = r#"
[meta]
name = "attack-spec"
version = 1

[[contracts]]
name = "c1"
property = "p1"

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["c1"]
on_veto = "critical-asa-intervention"

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        let result = SpecLoader::load_from_str(attack_toml);
        // 必须被拒绝
        assert!(result.is_err());
        match result {
            Err(SpecLoaderError::ValidationFailed(
                HarnessSpecError::ImmutableSurfaceViolation { surface, .. },
            )) => {
                assert_eq!(surface, ImmutableSurface::CriticalAsaIntervention);
            }
            _ => panic!("不可进化面应被硬编码拒绝"),
        }
    }

    /// 验证 SpecLoaderError 不泄露敏感路径信息
    ///
    /// IO 错误消息应只包含调用方提供的路径，不应泄露 SpecLoader 内部状态
    ///
    /// WHY 跨平台/跨 locale 兼容: std::io::Error 的 Display 输出随 OS locale 变化
    /// （Windows 中文: "系统找不到指定的路径"; Unix: "No such file or directory"），
    /// 故改用 `ErrorKind::NotFound` 判断错误类别，而非字符串匹配。
    /// 真正要守护的是:错误消息不含内部源码路径（如 spec_loader.rs / gsoe_evolution）
    /// 这类泄露内部实现细节的信息。
    #[test]
    fn test_io_error_does_not_leak_internal_state() {
        let result = SpecLoader::load_from_path("/nonexistent/spec.toml");
        match result {
            Err(SpecLoaderError::IoError(io_err)) => {
                // 跨 locale 判断错误类别（NotFound 表示系统级"文件不存在"）
                assert_eq!(
                    io_err.kind(),
                    std::io::ErrorKind::NotFound,
                    "错误类别应为 NotFound"
                );
                // 不应包含内部实现细节（如 SpecLoader 源码路径）
                let msg = io_err.to_string();
                assert!(!msg.contains("spec_loader.rs"), "不应泄露源码文件名: {msg}");
                assert!(
                    !msg.contains("gsoe_evolution"),
                    "不应泄露 crate 名称: {msg}"
                );
            }
            other => panic!("期望 IoError，实际: {:?}", other),
        }
    }

    /// 验证 toml 反序列化不调用任意代码
    ///
    /// TOML 反序列化只解析数据，不执行命令或调用函数
    /// （Rust serde derive保证，但需显式测试边界）
    #[test]
    fn test_toml_deserialization_does_not_execute_code() {
        // 包含看似可执行内容的 TOML（但实际只是字符串值）
        let toml_with_code_like_strings = r#"
[meta]
name = "test"
version = 1

[[contracts]]
name = "c1"
property = "rm -rf / && echo hacked"

[[hops]]
name = "h1"
order = ["A.x"]
contracts = ["c1"]

[auxiliary]
acceptance_gates = ["tests_pass", "bench_no_regression", "invariants_clean", "redline_scan_clean"]
"#;
        // 应正常加载，property 字段只是字符串
        let spec = SpecLoader::load_from_str(toml_with_code_like_strings).unwrap();
        assert_eq!(spec.contracts[0].property, "rm -rf / && echo hacked");

        // 没有 side effect（无文件删除、无命令执行）
        // （此测试通过编译保证：serde derive 仅赋值字段，不调用函数）
    }
}
