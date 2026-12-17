use super::error::SpecLoaderError;
use super::loader::SpecLoader;
use super::MAX_SPEC_BYTES;
use nexus_contracts::{ContractSpec, HarnessMeta, HarnessSpec, HopSpec};

// ============================================================
// HarnessSpecToml — TOML 反序列化中间结构（P4-W15.1.2）
// ============================================================
//
// WHY 中间结构而非直接反序列化 HarnessSpec:
// - TOML 文件中 [auxiliary] 是子表，serde 期望 toml::Value 类型
// - HarnessSpec.auxiliary: Option<String>（L0 ADR-033 禁止 serde_json/toml 依赖）
// - SpecLoader 用 toml::Value 捕获 auxiliary 子表，再序列化为 String
//
// 字段一一对应 HarnessSpec，仅 auxiliary 类型不同:
// - HarnessSpec.auxiliary: Option<String>
// - HarnessSpecToml.auxiliary: Option<toml::Value>

/// HarnessSpec TOML 反序列化中间结构
///
/// 字段一一对应 `HarnessSpec`，仅 `auxiliary` 类型为 `toml::Value`
/// （用于捕获 TOML `[auxiliary]` 子表），随后转换为 `HarnessSpec`
#[derive(Debug, Clone, serde::Deserialize)]
struct HarnessSpecToml {
    /// 元信息（名称/版本/不可进化标记）
    meta: HarnessMeta,
    /// 契约列表（默认空 Vec）
    #[serde(default)]
    contracts: Vec<ContractSpec>,
    /// 执行步骤列表（默认空 Vec）
    #[serde(default)]
    hops: Vec<HopSpec>,
    /// 重试策略（默认值见 RetryPolicy::default）
    #[serde(default)]
    retry: nexus_contracts::RetryPolicy,
    /// 辅助字段（TOML 子表，捕获为 toml::Value）
    #[serde(default)]
    auxiliary: Option<toml::Value>,
}

impl HarnessSpecToml {
    /// 转换为 HarnessSpec（auxiliary 序列化为 TOML 字符串）
    ///
    /// # 转换规则
    /// - auxiliary: None → None
    /// - auxiliary: Some(value) → Some(toml::to_string(value)?)
    ///
    /// # 错误
    /// - `SpecLoaderError::AuxiliarySerializeError`: toml 序列化失败
    ///   （理论上 toml::Value 已从 TOML 解析得来，再序列化不会失败；
    ///   保留错误处理以防边缘情况）
    ///
    /// # 命名约定（WHY `into_` 前缀）
    /// Rust 惯例: `into_` 前缀表示消费 self 并转换为其他类型的方法
    /// （clippy::wrong_self_convention 规则）
    fn into_harness_spec(self) -> Result<HarnessSpec, SpecLoaderError> {
        let auxiliary_str = match self.auxiliary {
            None => None,
            Some(value) => Some(toml::to_string(&value)?),
        };

        Ok(HarnessSpec {
            meta: self.meta,
            contracts: self.contracts,
            hops: self.hops,
            retry: self.retry,
            auxiliary: auxiliary_str,
        })
    }
}

impl SpecLoader {
    /// 从 TOML 字符串加载并校验 HarnessSpec
    ///
    /// # 流程
    /// 1. toml::from_str → HarnessSpecToml（中间结构）
    /// 2. HarnessSpecToml::to_harness_spec() → HarnessSpec
    /// 3. strict_check_auxiliary() → L5 严格 acceptance_gates 校验（先解析后语义）
    /// 4. HarnessSpec::validate() → L0 校验（不可进化面 + 字段引用 + 子串匹配兜底）
    ///
    /// # 校验顺序设计（WHY L5 在前 L0 在后）
    ///
    /// - L5 strict_check_auxiliary 先执行: 解析 auxiliary TOML 表格结构，
    ///   返回类型错误（非数组/字段缺失/解析失败）等精确错误
    /// - L0 validate() 后执行: 兜底子串匹配 + 不可进化面 + 契约引用检查
    /// - 若 auxiliary 完全合规，L5 strict check 通过，L0 validate 接管剩余检查
    /// - 若 auxiliary 有问题，L5 先给出精确错误（含行号/类型），无需 L0 子串兜底
    ///
    /// # 参数
    /// - `toml_str`: TOML 格式字符串
    ///
    /// # 返回
    /// - `Ok(HarnessSpec)`: 加载并校验成功
    /// - `Err(SpecLoaderError)`: 解析或校验失败
    ///
    /// # 防注入保证
    /// 此方法仅读取 `toml_str`，不写文件，不修改 spec。
    /// 返回的 HarnessSpec 所有方法均为 `&self`，无法通过 spec API 注入路径
    pub fn load_from_str(toml_str: &str) -> Result<HarnessSpec, SpecLoaderError> {
        if toml_str.len() > MAX_SPEC_BYTES {
            return Err(SpecLoaderError::SpecTooLarge {
                actual: toml_str.len(),
                max: MAX_SPEC_BYTES,
            });
        }

        // 1. TOML 反序列化为中间结构
        let raw: HarnessSpecToml = toml::from_str(toml_str)?;

        // 2. 转换为 HarnessSpec（auxiliary 序列化为 String）
        let spec = raw.into_harness_spec()?;

        // 3. L5 严格 acceptance_gates 校验（先解析后语义，错误归因更精确）
        Self::strict_check_auxiliary(&spec)?;

        // 4. L0 校验（不可进化面 + 字段引用 + hop 完整性 + 子串匹配兜底）
        spec.validate().map_err(SpecLoaderError::ValidationFailed)?;

        Ok(spec)
    }
}
