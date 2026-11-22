//! 错误签名提取 — OpenMLE 结构化收集 + 哈希去重（设计文档 §9.3，W3-B 收缩为自由函数面）
//!
//! 对应架构层: **L4 Security**（seccore 子模块）
//! 对应设计源: `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范_二十三篇论文融合权威版.md` §9.3
//! 对应论文: 清华 OpenMLE（错误签名 + 结构化收集 + 哈希去重）
//! 对应 ADR: ADR-049 决策 1（error-signature-collector 落点 seccore，内嵌模块）
//!
//! # W3-B 状态机面减法（L4 第二波，2026-11-22，Ω₁-Sparse）
//! 原 `ErrorSignatureCollector` 结构体（known_patterns 实例字段 + signature_frequency /
//! error_type_frequency / signature_to_type 频率聚类状态 + extract_and_publish /
//! extract_and_check_repeat 组合根入口）全域零生产消费者——生产唯一消费方是
//! pvl-layer card_generator 的 `compute_error_hash` 自由函数（ExecutionFeedbackIntegrator
//! 同源保留）。频率聚类无消费者，且 extract_and_publish 自陈「组合根调用入口」但
//! 全仓零调用（P-7 虚假承诺），故状态机物理删除，`extract` 收敛为纯自由函数
//! （提取语义与原收集器逐位一致）。`ErrorSignatureMatched` 事件的唯一生产发布路径
//! 随 extract_and_publish 同删；该事件本身已于 ADR-333 前批 U3（2026-11-22，用户
//! 书面授权）六锁整面退役（变体/注册行/mpsc 旁路清单/计数锁/台账/登记面同批删除，
//! 序数 142 空洞保留）,原实态登记行 scripts/event_ownership_baseline.txt 已按
//! 「变体不存在 ⇒ 登记行必删」规则移除（wire 帧反序列化路径不受影响）。
//!
//! # 核心职责
//! - **5 个已知模式正则**: CompilationError / RuntimePanic / AssertionFailure /
//!   TestFailure / Timeout
//! - **通用回退**: error/failed/panic 关键词命中
//! - **SHA-256 哈希**: `compute_error_hash` 取前 16 位十六进制（补 Phase 0 L0 遗留，
//!   与 L3 `idx_error_hash` 对齐）
//!
//! # 设计约束（铁律）
//!
//! - **铁律7**: 错误签名结构化收集，支持哈希去重（去重由哈希消费方按 error_hash 承担）
//! - **D-3**: 哈希计算用 sha2（seccore 已有，复用 audit.rs 模式），与 L3 idx_error_hash
//!   对齐（同为 SHA-256 前 16 位十六进制）
//! - **纯函数提取**: extract 无状态、无副作用（W3-B 后），同一输入恒定同一输出

use nexus_contracts::experience_card::ErrorSignature;
use regex::Regex;
use sha2::{Digest, Sha256};

/// 错误摘要最大长度（截取前 100 字符，避免过长签名）
const SUMMARY_MAX_LEN: usize = 100;

/// 计算错误签名哈希 — SHA-256 前 16 位十六进制（D-3，补 Phase 0 L0 遗留）
///
/// 哈希内容: `error_type || \x00 || summary`（分隔符防字段拼接歧义）。
/// 与 L3 `ExperienceCardStorage` 的 `idx_error_hash` 索引对齐（同为前 16 位）。
///
/// # 参数
/// - `error_type`: 错误类型（如 "CompilationError"）
/// - `summary`: 错误摘要（已截取前 100 字符）
///
/// # 返回
/// SHA-256 哈希的前 16 位十六进制字符串（32 字符 SHA-256 的前 16 字符）
pub fn compute_error_hash(error_type: &str, summary: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(error_type.as_bytes());
    hasher.update(b"\x00");
    hasher.update(summary.as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}

/// 内置已知模式正则 — 惰性编译一次、进程级共享（W3-B 前为收集器实例字段）。
///
/// WHY OnceLock 而非每次调用编译:5 个正则的编译成本从「每次构造收集器」
/// 收敛为进程一次;惰性初始化保证无错误提取需求的路径零开销。借用型返回
/// （&'static [(Regex, &str)]）避免调用方侧的所有权搬运。
fn known_patterns() -> &'static [(Regex, &'static str)] {
    static PATTERNS: std::sync::OnceLock<Vec<(Regex, &'static str)>> = std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            // 1. 编译错误: error[E0308]: mismatched types
            (
                compile_known_pattern(r"error\[(?P<type>E\d+)\]:\s*(?P<summary>.+)"),
                "CompilationError",
            ),
            // 2. 运行时 panic: thread 'main' panicked at src/x.rs:42, message
            (
                compile_known_pattern(
                    r"thread '\w+' panicked at (?P<location>.+?),\s*(?P<summary>.+)",
                ),
                "RuntimePanic",
            ),
            // 3. 断言失败: assertion failed: xxx
            (
                compile_known_pattern(r"assertion failed:\s*(?P<summary>.+)"),
                "AssertionFailure",
            ),
            // 4. 测试失败: test result: FAILED. 2 failed, 3 passed
            (
                compile_known_pattern(
                    r"test result: FAILED\.\s*(?P<summary>\d+ failed, \d+ passed)",
                ),
                "TestFailure",
            ),
            // 5. 超时: timeout after 5000ms
            (
                compile_known_pattern(r"timeout after (?P<duration>\d+ms)"),
                "Timeout",
            ),
        ]
    })
}

/// 编译内置模式正则。
///
/// # Panics
/// 当 `pattern` 非法时 panic——所有调用点均为编译期字面量正则,
/// 任何失败都是开发期缺陷(不变量契约),不存在运行期输入路径。
fn compile_known_pattern(pattern: &str) -> Regex {
    match Regex::new(pattern) {
        Ok(re) => re,
        Err(e) => panic!("内置正则非法(开发期缺陷): {e}"),
    }
}

/// 提取错误签名 — 模式匹配 → 哈希（W3-B 后为纯自由函数，语义与原收集器
/// `ErrorSignatureCollector::extract` 逐位一致：模式序、summary 截取、
/// 通用回退关键词序均未变，仅移除无消费者的频率统计副作用）。
///
/// # 参数
/// - `output`: 执行输出（stdout/stderr）
/// - `location`: 错误位置（外部传入，如 "src/lib.rs:42"）
///
/// # 返回
/// - `Some(ErrorSignature)`: 匹配到已知模式或通用回退
/// - `None`: 无错误信号
pub fn extract(output: &str, location: &str) -> Option<ErrorSignature> {
    for (pattern, error_type) in known_patterns() {
        if let Some(captures) = pattern.captures(output) {
            let summary = captures
                .name("summary")
                .map(|m| m.as_str().to_string())
                .unwrap_or_else(|| output.lines().next().unwrap_or("").to_string());
            let summary = truncate_summary(&summary);
            let hash = compute_error_hash(error_type, &summary);
            return Some(ErrorSignature {
                error_type: Box::from(*error_type),
                error_location: location.to_string().into_boxed_str(),
                error_summary: summary.into_boxed_str(),
                error_hash: hash.into_boxed_str(),
            });
        }
    }
    // 通用回退: error/failed/panic 关键词（与原收集器同序——先命中先返回）
    let keywords = [
        ("error", "GenericError"),
        ("Error", "GenericError"),
        ("ERROR", "GenericError"),
        ("failed", "GenericFailure"),
        ("Failed", "GenericFailure"),
        ("panic", "GenericPanic"),
        ("Panic", "GenericPanic"),
    ];
    for (keyword, error_type) in &keywords {
        if output.contains(keyword) {
            let first_line = output.lines().next().unwrap_or("");
            let summary = truncate_summary(first_line);
            let hash = compute_error_hash(error_type, &summary);
            return Some(ErrorSignature {
                error_type: Box::from(*error_type),
                error_location: location.to_string().into_boxed_str(),
                error_summary: summary.into_boxed_str(),
                error_hash: hash.into_boxed_str(),
            });
        }
    }
    None
}

/// 截取错误摘要前 SUMMARY_MAX_LEN 字符
fn truncate_summary(s: &str) -> String {
    s.chars().take(SUMMARY_MAX_LEN).collect()
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn compute_error_hash_deterministic_16_chars() {
        let h1 = compute_error_hash("CompilationError", "mismatched types");
        let h2 = compute_error_hash("CompilationError", "mismatched types");
        assert_eq!(h1, h2, "同输入哈希应确定");
        assert_eq!(h1.len(), 16, "哈希应为前 16 位十六进制");
        // 不同输入哈希不同
        let h3 = compute_error_hash("CompilationError", "different summary");
        assert_ne!(h1, h3);
        let h4 = compute_error_hash("RuntimePanic", "mismatched types");
        assert_ne!(h1, h4, "不同 error_type 哈希应不同");
    }

    #[test]
    fn extract_compilation_error() {
        let output = "error[E0308]: mismatched types\n  --> src/main.rs:10";
        let sig = extract(output, "src/main.rs:10").expect("应匹配");
        assert_eq!(sig.error_type.as_ref(), "CompilationError");
        assert!(sig.error_summary.as_ref().contains("mismatched types"));
        assert_eq!(sig.error_hash.len(), 16);
    }

    #[test]
    fn extract_runtime_panic() {
        let output = "thread 'main' panicked at src/lib.rs:42, index out of bounds";
        let sig = extract(output, "src/lib.rs:42").expect("应匹配");
        assert_eq!(sig.error_type.as_ref(), "RuntimePanic");
        assert!(sig.error_summary.as_ref().contains("index out of bounds"));
    }

    #[test]
    fn extract_assertion_failure() {
        let output = "assertion failed: x == y";
        let sig = extract(output, "test.rs:5").expect("应匹配");
        assert_eq!(sig.error_type.as_ref(), "AssertionFailure");
        assert!(sig.error_summary.as_ref().contains("x == y"));
    }

    #[test]
    fn extract_test_failure() {
        let output = "test result: FAILED. 2 failed, 3 passed; 0 ignored";
        let sig = extract(output, "tests/x.rs").expect("应匹配");
        assert_eq!(sig.error_type.as_ref(), "TestFailure");
        assert!(sig.error_summary.as_ref().contains("2 failed, 3 passed"));
    }

    #[test]
    fn extract_timeout() {
        let output = "operation timeout after 5000ms";
        let sig = extract(output, "cmd").expect("应匹配");
        assert_eq!(sig.error_type.as_ref(), "Timeout");
    }

    #[test]
    fn extract_generic_fallback() {
        // 无已知模式，但含 "error" 关键词 → 通用回退
        let output = "some unknown error occurred in module";
        let sig = extract(output, "mod.rs").expect("应通用回退");
        assert_eq!(sig.error_type.as_ref(), "GenericError");
    }

    #[test]
    fn extract_no_error_returns_none() {
        let output = "build succeeded, all tests passed cleanly";
        // 无 error/failed/panic 关键词（"passed" 不含 "failed"）
        let result = extract(output, "build");
        assert!(result.is_none(), "无错误信号应返回 None");
    }

    #[test]
    fn extract_empty_output_returns_none() {
        assert!(extract("", "loc").is_none());
    }

    #[test]
    fn summary_truncated_to_max_len() {
        let long_summary = "x".repeat(200);
        let output = format!("assertion failed: {long_summary}");
        let sig = extract(&output, "loc").expect("应匹配");
        assert_eq!(
            sig.error_summary.chars().count(),
            SUMMARY_MAX_LEN,
            "摘要应截取前 100 字符"
        );
    }

    // ----------------------------------------------------------
    // 边界测试（§9.3 五模式 + 回退已全覆盖；此处分场景补边界）
    // ----------------------------------------------------------

    /// 通用回退各关键词大小写变体映射到正确错误类型
    #[test]
    fn generic_fallback_keyword_variants_map_correctly() {
        let cases = [
            // 输出, 预期 error_type
            ("some unknown error in module", "GenericError"),
            ("An Error occurred", "GenericError"),
            ("FATAL ERROR OCCURRED", "GenericError"),
            ("operation failed quietly", "GenericFailure"),
            ("The build Failed", "GenericFailure"),
            ("sudden panic in worker", "GenericPanic"),
            ("Panic detected", "GenericPanic"),
        ];
        for (output, expected) in cases {
            let sig = extract(output, "loc").expect("应触发回退");
            assert_eq!(sig.error_type.as_ref(), expected, "输出: {output}");
        }
    }

    /// 已知模式优先于通用关键词回退（输出同时含两者时，模式命中先返回）
    #[test]
    fn known_pattern_takes_precedence_over_generic_keyword() {
        // 同时含 "error[E0308]"（已知模式）与 "failed"（通用回退失败关键词）
        let output = "error[E0308]: mismatched types\n  [INFO] some steps failed";
        let sig = extract(output, "src/main.rs:3").expect("应命中模式");
        // 先匹配 CompilationError，不应回退为 GenericFailure
        assert_eq!(sig.error_type.as_ref(), "CompilationError");
    }

    /// 空 error_type 与空 summary 哈希仍确定且为 16 位
    #[test]
    fn compute_error_hash_empty_inputs_deterministic() {
        let h1 = compute_error_hash("", "");
        let h2 = compute_error_hash("", "");
        assert_eq!(h1, h2, "空输入哈希应确定");
        assert_eq!(h1.len(), 16, "哈希恒为前 16 位十六进制");
    }
}
