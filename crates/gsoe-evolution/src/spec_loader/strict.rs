use super::error::SpecLoaderError;
use super::loader::SpecLoader;
use nexus_contracts::{HarnessSpec, REQUIRED_ACCEPTANCE_GATES};

impl SpecLoader {
    /// 严格校验 auxiliary 字段的 acceptance_gates（L5 严格检查）
    ///
    /// # 校验规则
    /// 1. auxiliary 必须存在（None → EmptyAuxiliary 错误）
    /// 2. auxiliary 必须可解析为 TOML 表格（toml::from_str）
    /// 3. 表格必须包含 acceptance_gates 字段
    /// 4. acceptance_gates 必须是字符串数组
    /// 5. 数组必须包含全部 4 个强制门
    ///
    /// # 与 L0 validate() 的差异
    /// - L0 validate(): 仅做子串匹配（auxiliary.contains("tests_pass")）
    /// - L5 strict_check: 解析 TOML 表格，验证 acceptance_gates 数组结构
    ///
    /// WHY 严格校验在 L5:
    /// - L0 ADR-033 禁止依赖 serde_json/toml
    /// - L5 gsoe-evolution 已依赖 toml，可解析 TOML 子表
    /// - 严格校验防止攻击者构造"tests_pass_anything"绕过子串匹配
    pub(crate) fn strict_check_auxiliary(spec: &HarnessSpec) -> Result<(), SpecLoaderError> {
        let auxiliary_str = spec
            .auxiliary
            .as_ref()
            .ok_or(SpecLoaderError::EmptyAuxiliary)?;

        // 解析 auxiliary 字符串为 TOML Value
        let aux_value: toml::Value =
            toml::from_str(auxiliary_str).map_err(|e| SpecLoaderError::AuxiliaryParseError {
                reason: format!("auxiliary 字段无法解析为 TOML: {}", e),
            })?;

        // 必须是表格类型
        let aux_table = aux_value
            .as_table()
            .ok_or(SpecLoaderError::AuxiliaryParseError {
                reason: "auxiliary 字段必须是 TOML 表格".to_string(),
            })?;

        // 必须包含 acceptance_gates 字段
        let gates_value =
            aux_table
                .get("acceptance_gates")
                .ok_or(SpecLoaderError::AuxiliaryParseError {
                    reason: "auxiliary.acceptance_gates 字段缺失".to_string(),
                })?;

        // acceptance_gates 必须是字符串数组
        let gates_array = gates_value
            .as_array()
            .ok_or(SpecLoaderError::AuxiliaryParseError {
                reason: "auxiliary.acceptance_gates 必须是字符串数组".to_string(),
            })?;

        // 逐元素校验，避免非法值被静默丢弃后只剩四项强制门。
        let mut gates = Vec::with_capacity(gates_array.len());
        for (index, value) in gates_array.iter().enumerate() {
            let gate = value
                .as_str()
                .ok_or_else(|| SpecLoaderError::AuxiliaryParseError {
                    reason: format!("acceptance_gates[{index}] 必须是字符串"),
                })?;
            gates.push(gate.to_string());
        }

        // 检查全部 4 个强制门存在（精确匹配，非子串）
        let missing: Vec<String> = REQUIRED_ACCEPTANCE_GATES
            .iter()
            .filter(|required| !gates.iter().any(|g| g == *required))
            .map(|s| s.to_string())
            .collect();

        if !missing.is_empty() {
            return Err(SpecLoaderError::MissingAcceptanceGates { missing });
        }

        Ok(())
    }
}
