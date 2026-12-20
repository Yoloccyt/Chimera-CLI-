use super::error::SpecRegistryError;
use super::SpecRegistry;

impl SpecRegistry {
    /// 捕获注册表持久化快照(D-07,组合根 save 专用)。
    ///
    /// 输出 specs 扁平列表(按 (name, version) 排序,编码确定性)与 active
    /// 指针拷贝。**不含 candidates**(候选 CI 证据物化于临时工作区,重启后
    /// 必然漂移,持久化只会留下必然 promote 失败的陈旧入口)。
    #[must_use]
    pub fn capture(&self) -> crate::state::snapshot::RegistrySnapshot {
        let mut specs: Vec<crate::state::snapshot::PersistedSpec> = self
            .specs
            .iter()
            .flat_map(|(name, versions)| {
                versions.iter().map(
                    move |(version, spec)| crate::state::snapshot::PersistedSpec {
                        name: name.clone(),
                        version: *version,
                        spec: spec.clone(),
                        source: self
                            .sources
                            .get(&(name.clone(), *version))
                            .cloned()
                            .unwrap_or_else(|| "spec-registry".to_string()),
                    },
                )
            })
            .collect();
        specs.sort_by(|a, b| (&a.name, a.version).cmp(&(&b.name, b.version)));
        crate::state::snapshot::RegistrySnapshot {
            specs,
            active: self.active.clone(),
        }
    }

    /// 从持久化快照恢复注册表(D-07,组合根 hydrate 专用)。
    ///
    /// 追加恢复 specs(含来源侧表)与 active 指针;**清空 candidates**
    /// (本就不持久化)。调用方须保证注册表为新建空表(重复 restore 会按
    /// append-only 语义叠加,与重复 register 同语义)。
    ///
    /// # 错误
    /// - `InternalInvariant`:active 指针指向未恢复 spec(载荷损坏);
    ///   fail-closed,不构建半恢复注册表。
    pub fn restore(
        &mut self,
        snapshot: crate::state::snapshot::RegistrySnapshot,
    ) -> Result<(), SpecRegistryError> {
        for persisted in snapshot.specs {
            self.specs
                .entry(persisted.name.clone())
                .or_default()
                .insert(persisted.version, persisted.spec);
            self.sources
                .insert((persisted.name, persisted.version), persisted.source);
        }
        for (name, version) in snapshot.active {
            let exists = self
                .specs
                .get(&name)
                .is_some_and(|versions| versions.contains_key(&version));
            if !exists {
                return Err(SpecRegistryError::InternalInvariant {
                    invariant: "快照 active 指针指向未恢复的 spec(载荷损坏)".to_string(),
                    name,
                    version,
                });
            }
            self.active.insert(name, version);
        }
        self.candidates.clear();
        Ok(())
    }
}
