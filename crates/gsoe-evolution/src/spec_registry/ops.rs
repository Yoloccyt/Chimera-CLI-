use super::error::SpecRegistryError;
use super::SpecRegistry;
use nexus_contracts::{HarnessSpec, ImmutableSurface};

impl SpecRegistry {
    /// 按 (name, version) 获取 spec
    ///
    /// # 返回
    /// - `Some(&HarnessSpec)`: 找到对应版本
    /// - `None`: name 或 version 不存在
    pub fn get(&self, name: &str, version: u32) -> Option<&HarnessSpec> {
        self.specs.get(name)?.get(&version)
    }

    /// 获取当前激活版本
    ///
    /// # 返回
    /// - `Some(&HarnessSpec)`: 找到 active 版本
    /// - `None`: name 未注册或无 active
    pub fn get_active(&self, name: &str) -> Option<&HarnessSpec> {
        let version = self.active.get(name)?;
        self.get(name, *version)
    }

    /// 列出 name 的所有已注册版本（升序）
    ///
    /// # 返回
    /// - `Vec<u32>`: 版本号列表（升序）；空 Vec 表示 name 未注册
    pub fn list_versions(&self, name: &str) -> Vec<u32> {
        match self.specs.get(name) {
            Some(versions) => {
                let mut v: Vec<u32> = versions.keys().copied().collect();
                v.sort_unstable();
                v
            }
            None => Vec::new(),
        }
    }

    /// 返回从初始版本到当前 active 的完整版本链
    ///
    /// # 流程
    /// 1. 从 active 开始
    /// 2. 沿 parent 链向前追溯
    /// 3. 反转链表（初始→当前）
    ///
    /// # 返回
    /// - `Ok(Vec<u32>)`: 版本链（初始版本在前，active 在末尾）
    /// - `Err(NoActiveVersion)`: name 无 active
    pub fn lineage(&self, name: &str) -> Result<Vec<u32>, SpecRegistryError> {
        let mut chain: Vec<u32> = Vec::new();
        let mut current =
            self.active
                .get(name)
                .copied()
                .ok_or_else(|| SpecRegistryError::NoActiveVersion {
                    name: name.to_string(),
                })?;

        // 从 active 向前追溯 parent 链
        loop {
            chain.push(current);
            // WHY ok_or_else + ?: current 来自 specs 表中已注册的版本号
            // （初始来自 active，后续来自 parent 字段），register 的不变式保证
            // 这些版本一定存在于 specs 表。但为避免 panic，使用 InternalInvariant
            // 传播错误，若触发则说明数据结构不一致（bug）。
            let spec =
                self.get(name, current)
                    .ok_or_else(|| SpecRegistryError::InternalInvariant {
                        invariant: "lineage 追溯的版本必须存在于 specs 表".to_string(),
                        name: name.to_string(),
                        version: current,
                    })?;
            match spec.meta.parent {
                Some(parent) => current = parent,
                None => break, // 到达初始版本
            }
        }

        // 反转：初始在前，active 在末尾
        chain.reverse();
        Ok(chain)
    }

    /// 列出所有已注册的 spec 名称
    ///
    /// # 返回
    /// - `Vec<String>`: 名称列表（无序，可按需排序）
    pub fn list_names(&self) -> Vec<String> {
        self.specs.keys().cloned().collect()
    }

    /// 返回不可进化面清单（透传 L0 API，便于调用方安全审计）
    ///
    /// WHY 提供: 调用方（如 GsoeEvolutionEngine）可能需要枚举不可进化面
    /// 做安全审计。此方法透传 `HarnessSpec::immutable_surfaces()`
    // 当前长度 = 32。历史：C-64b 曾 32→33；ADR-333 前批 U3（2026-11-22）
    // 删除 ErrorSignatureMatched / CriticalErrorSignatureMatched 后 33→32。
    // 本处仅透传 `HarnessSpec::immutable_surfaces()`，长度由 L0 契约钉住。
    pub fn immutable_surfaces() -> &'static [ImmutableSurface; 32] {
        HarnessSpec::immutable_surfaces()
    }

    /// 返回 name 的已注册版本数
    ///
    /// # 返回
    /// - `usize`: 版本数；0 表示 name 未注册
    pub fn version_count(&self, name: &str) -> usize {
        self.specs.get(name).map(|v| v.len()).unwrap_or(0)
    }

    /// 返回注册表中的 spec 总数（所有 name 的所有 version 之和）
    pub fn total_specs(&self) -> usize {
        self.specs.values().map(|v| v.len()).sum()
    }
}
