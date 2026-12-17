use super::error::SpecRegistryError;
use super::{CandidateState, SpecRegistry};
use crate::ci_gate::CandidateCiEvidence;
use nexus_contracts::HarnessSpec;

impl SpecRegistry {
    /// 获取候选版本（A/B 测试）
    ///
    /// # 返回
    /// - `Some(&HarnessSpec)`: 找到 candidate 版本
    /// - `None`: name 未设置 candidate
    pub fn get_candidate(&self, name: &str) -> Option<&HarnessSpec> {
        self.get(name, self.candidates.get(name)?.version)
    }

    /// 设置候选版本（A/B 测试入口）
    ///
    /// # 参数
    /// - `name`: spec 名称
    /// - `version`: 候选版本号（必须已注册）
    /// - `evidence`: 真实 cargo CI 通过后提取的候选绑定证据
    ///
    /// # 返回
    /// - `Ok(())`: 设置成功
    /// - `Err(SpecNotFound)`: name/version 未注册
    pub fn set_candidate(
        &mut self,
        name: &str,
        version: u32,
        evidence: CandidateCiEvidence,
    ) -> Result<(), SpecRegistryError> {
        let candidate =
            self.get(name, version)
                .cloned()
                .ok_or_else(|| SpecRegistryError::SpecNotFound {
                    name: name.to_string(),
                    version,
                })?;
        let active_version =
            self.active
                .get(name)
                .copied()
                .ok_or_else(|| SpecRegistryError::NoActiveVersion {
                    name: name.to_string(),
                })?;
        self.validate_candidate(name, &candidate, active_version)?;
        evidence.validate_for_promote(&candidate).map_err(|error| {
            SpecRegistryError::CandidateEvidenceMismatch {
                name: name.to_string(),
                version,
                reason: error.to_string(),
            }
        })?;
        self.candidates.insert(
            name.to_string(),
            CandidateState {
                version,
                evidence,
                active_version,
            },
        );
        Ok(())
    }

    /// 将候选版本提升为激活版本
    ///
    /// # 流程
    /// 1. 检查 candidate 是否存在 → NoCandidate
    /// 2. 复核 active 基线、后代关系、CI 证据、产物与工作树指纹
    /// 3. 全部通过后才将 candidate 设为 active 并清除候选状态
    ///
    /// # 返回
    /// - `Ok(u32)`: 新的 active 版本号
    /// - `Err(NoCandidate)`: name 未设置 candidate
    pub fn promote_candidate(&mut self, name: &str) -> Result<u32, SpecRegistryError> {
        let state =
            self.candidates
                .get(name)
                .cloned()
                .ok_or_else(|| SpecRegistryError::NoCandidate {
                    name: name.to_string(),
                })?;
        let active_version =
            self.active
                .get(name)
                .copied()
                .ok_or_else(|| SpecRegistryError::NoActiveVersion {
                    name: name.to_string(),
                })?;
        if active_version != state.active_version {
            return Err(SpecRegistryError::CandidateEvidenceMismatch {
                name: name.to_string(),
                version: state.version,
                reason: format!(
                    "设置候选后 active 已从 {} 变为 {active_version}",
                    state.active_version
                ),
            });
        }
        let candidate = self.get(name, state.version).cloned().ok_or_else(|| {
            SpecRegistryError::InternalInvariant {
                invariant: "候选版本必须存在于 specs 表".to_string(),
                name: name.to_string(),
                version: state.version,
            }
        })?;
        self.validate_candidate(name, &candidate, active_version)?;
        state
            .evidence
            .validate_for_promote(&candidate)
            .map_err(|error| SpecRegistryError::CandidateEvidenceMismatch {
                name: name.to_string(),
                version: state.version,
                reason: error.to_string(),
            })?;

        self.active.insert(name.to_string(), state.version);
        self.candidates.remove(name);
        Ok(state.version)
    }

    fn validate_candidate(
        &self,
        name: &str,
        candidate: &HarnessSpec,
        active_version: u32,
    ) -> Result<(), SpecRegistryError> {
        if candidate.meta.version <= active_version {
            return Err(SpecRegistryError::CandidateNotDescendant {
                name: name.to_string(),
                candidate: candidate.meta.version,
                active: active_version,
            });
        }
        let mut current = candidate.meta.version;
        let mut visited = std::collections::HashSet::new();
        while current != active_version {
            if !visited.insert(current) {
                return Err(SpecRegistryError::CandidateNotDescendant {
                    name: name.to_string(),
                    candidate: candidate.meta.version,
                    active: active_version,
                });
            }
            let spec = self.get(name, current).ok_or_else(|| {
                SpecRegistryError::CandidateNotDescendant {
                    name: name.to_string(),
                    candidate: candidate.meta.version,
                    active: active_version,
                }
            })?;
            current =
                spec.meta
                    .parent
                    .ok_or_else(|| SpecRegistryError::CandidateNotDescendant {
                        name: name.to_string(),
                        candidate: candidate.meta.version,
                        active: active_version,
                    })?;
        }
        Ok(())
    }

    /// 一键回滚到父版本
    ///
    /// # 流程
    /// 1. 获取当前 active 版本
    /// 2. 读取 active 版本的 meta.parent
    /// 3. 若 parent=None → NoParentToRollback
    /// 4. 将 active 设为 parent 版本
    ///
    /// # 返回
    /// - `Ok(u32)`: 回滚后的版本号（原 active 的 parent）
    /// - `Err(NoActiveVersion)`: name 无 active
    /// - `Err(NoParentToRollback)`: active 已是初始版本
    pub fn rollback(&mut self, name: &str) -> Result<u32, SpecRegistryError> {
        let active_version =
            self.active
                .get(name)
                .copied()
                .ok_or_else(|| SpecRegistryError::NoActiveVersion {
                    name: name.to_string(),
                })?;

        // WHY ok_or_else + ?: active_version 来自 self.active 表，而 register 保证
        // 写入 active 前已将 spec 插入 specs 表（不变式保证）。但为避免 panic，
        // 使用 InternalInvariant 传播错误，若触发则说明存在 bug。
        let active_spec =
            self.get(name, active_version)
                .ok_or_else(|| SpecRegistryError::InternalInvariant {
                    invariant: "active 版本必须存在于 specs 表".to_string(),
                    name: name.to_string(),
                    version: active_version,
                })?;

        let parent_version =
            active_spec
                .meta
                .parent
                .ok_or_else(|| SpecRegistryError::NoParentToRollback {
                    name: name.to_string(),
                    current: active_version,
                })?;

        // 设置 active 为 parent 版本
        self.active.insert(name.to_string(), parent_version);

        Ok(parent_version)
    }
}
