use super::error::SpecRegistryError;
use super::SpecRegistry;
use crate::spec_loader::SpecLoader;
// Task 3.10: EventMetadata 已下沉至 L0 nexus-contracts(ADR-033 扩展)
use event_bus::EventBus;
use nexus_contracts::{EventMetadata, HarnessSpec};
use nexus_events::NexusEvent;
use std::collections::HashMap;

impl SpecRegistry {
    /// 创建空注册表（无 EventBus 连接）
    pub fn new() -> Self {
        Self {
            specs: HashMap::new(),
            active: HashMap::new(),
            candidates: HashMap::new(),
            sources: HashMap::new(),
            event_bus: None,
        }
    }

    /// P5.2.3: 创建带 EventBus 连接的 SpecRegistry
    ///
    /// 注册成功后会通过 `publish_blocking` 发布 `SpecRegistered` 事件,
    /// 通知下游订阅者(parliament / efficiency-monitor / repo-wiki)。
    ///
    /// WHY 与 GsoeEvolutionEngine::with_event_bus 模式一致:
    /// 构造器 consume bus by value(EventBus 内部 Arc,克隆廉价),
    /// 调用方在 `with_event_bus` 之前无需 subscribe(因 register 是 sync 方法,
    /// publish_blocking 立即返回,订阅者可异步消费)。
    ///
    /// # 参数
    /// - `bus`: EventBus 连接(将被持有,用于后续 register 时发布事件)
    pub fn with_event_bus(bus: EventBus) -> Self {
        let mut registry = Self::new();
        registry.event_bus = Some(bus);
        registry
    }

    /// P5.2.3: 返回 EventBus 连接的引用(供测试与审计)
    pub fn event_bus(&self) -> Option<&EventBus> {
        self.event_bus.as_ref()
    }

    /// 注册新 spec 版本(默认 source="spec-registry")
    ///
    /// P5.2.3:委托给 `register_with_source(spec, "spec-registry")`,
    /// 保持 P4-W15.2.1 既有调用方向后兼容(无需指定 source)。
    ///
    /// # 参数
    /// - `spec`: 待注册的 HarnessSpec(必须通过 validate)
    ///
    /// # 返回
    /// - `Ok(u32)`: 注册成功,返回版本号
    /// - `Err(SpecRegistryError)`: 注册失败
    pub fn register(&mut self, spec: HarnessSpec) -> Result<u32, SpecRegistryError> {
        self.register_with_source(spec, "spec-registry")
    }

    /// P5.2.3: 注册新 spec 版本(显式指定 source)
    ///
    /// source 字段用于在 `SpecRegistered` 事件中标注注册来源,下游订阅者
    /// 可据此区分不同注册路径:
    /// - `"spec-registry"`:默认(由 `register` 调用)
    /// - `"rhi-cg-channel-b"`:通道 B 否决通过后注册(本任务 P5.2.3 主路径)
    /// - `"manual"`:手动注册(如运维人员介入)
    /// - `"ab-test"`:A/B 测试场景
    ///
    /// # 流程
    /// 1. 调用 `spec.validate()` 确保不可进化面合规
    /// 2. 检查 (name, version) 是否已存在 → VersionConflict
    /// 3. 检查同名旧版本 immutable 标记 → ImmutableSpecOverwrite
    /// 4. 检查 parent 链存在性 → ParentMissing
    /// 5. 插入到 `specs[name][version]`
    /// 6. 若 parent=None(初始版本),设置 active[name] = version
    /// 7. **P5.2.3 新增**:若已连接 EventBus,发布 SpecRegistered 事件
    ///
    /// # 不可进化面守护(P4-W15.2.3 + P5.2.3 强化)
    ///
    /// 三层守护:
    /// 1. **compile-time**:`HarnessSpec::validate()` 的 `ImmutableSurfaceViolation`
    /// 2. **runtime-register**:同名旧版本 `immutable=true` 时 `ImmutableSpecOverwrite`
    /// 3. **runtime-channel-B**(P5.2.3 强化):`into_gsoe_error` 将上述错误映射为
    ///    `GsoeError::ImmutableSurfaceViolated`,供通道 B 否决路径统一处理
    ///
    /// # 参数
    /// - `spec`: 待注册的 HarnessSpec(必须通过 validate)
    /// - `source`: 注册来源标识(写入 SpecRegistered.source 字段)
    ///
    /// # 返回
    /// - `Ok(u32)`: 注册成功,返回版本号
    /// - `Err(SpecRegistryError)`: 注册失败(校验/冲突/parent 缺失/不可进化面覆盖)
    ///
    /// # 防注入保证
    /// - 仅接受已 validate 的 HarnessSpec,不解析 TOML
    /// - 不修改 spec 内容(append-only 插入)
    /// - source 字段长度受 String 限制,无注入风险
    pub fn register_with_source(
        &mut self,
        spec: HarnessSpec,
        source: &str,
    ) -> Result<u32, SpecRegistryError> {
        // 1. registry 与 loader 共用严格 auxiliary 校验，避免绕过统一输入边界。
        SpecLoader::strict_check_auxiliary(&spec).map_err(|error| {
            SpecRegistryError::InvalidAuxiliary {
                reason: error.to_string(),
            }
        })?;

        // 直接入口与 SpecLoader 使用同一序列化字节预算，防止绕过加载边界。
        let canonical = toml::to_string(&spec)?;
        if canonical.len() > crate::spec_loader::MAX_SPEC_BYTES {
            return Err(SpecRegistryError::SerializedSpecTooLarge {
                actual: canonical.len(),
                max: crate::spec_loader::MAX_SPEC_BYTES,
            });
        }

        // 2. 调用 validate() 确保不可进化面合规(P4-W15.2.3 不可进化面硬编码)
        spec.validate()?;

        // 2. 提取字段信息(在 move 之前完成,供后续事件发布使用)
        let name = spec.meta.name.clone();
        let version = spec.meta.version;
        let parent = spec.meta.parent;

        // 3. 检查 (name, version) 是否已存在
        if self
            .specs
            .get(&name)
            .is_some_and(|v| v.contains_key(&version))
        {
            return Err(SpecRegistryError::VersionConflict { name, version });
        }

        // 4. 单根与版本单调性：active 只能经 promote/rollback 显式改变。
        if let Some(versions) = self.specs.get(&name) {
            if parent.is_none() {
                return Err(SpecRegistryError::MultipleRoot { name });
            }
            if let Some(max_existing) = versions.keys().max().copied() {
                if version <= max_existing {
                    return Err(SpecRegistryError::NonMonotonicVersion {
                        name,
                        version,
                        max_existing,
                    });
                }
            }
        }

        // 5. 检查同名旧版本的 immutable 标记
        // WHY: 若任何已注册版本 immutable=true,禁止注册新版本
        //      这是不可进化面的运行时守护
        if let Some(versions) = self.specs.get(&name) {
            for existing in versions.values() {
                if existing.meta.immutable {
                    return Err(SpecRegistryError::ImmutableSpecOverwrite { name });
                }
            }
        }

        // 5. 检查 parent 链存在性(若 parent=Some(p))
        if let Some(parent_version) = parent {
            let parent_exists = self
                .specs
                .get(&name)
                .is_some_and(|v| v.contains_key(&parent_version));
            if !parent_exists {
                return Err(SpecRegistryError::ParentMissing {
                    name,
                    parent: parent_version,
                });
            }
        }

        // 6. 插入到 specs[name][version]
        self.specs
            .entry(name.clone())
            .or_default()
            .insert(version, spec);

        // 6b. D-07: 记录注册来源(快照持久化侧表)
        self.sources
            .insert((name.clone(), version), source.to_string());

        // 7. 若 parent=None(初始版本),设为 active
        if parent.is_none() {
            self.active.insert(name.clone(), version);
        }

        // 8. P5.2.3: 发布 SpecRegistered 事件(若已连接 EventBus)
        //
        // WHY publish_blocking 而非 publish: register_with_source 是 sync 方法,
        //     无法 await(§4.4 红线 8:sync 方法用 publish_blocking,async 用 publish().await)
        // WHY 失败仅 warn: 注册本身是 source of truth(已写入 specs 表),
        //     事件丢失仅导致下游未通知,可由下次注册或主动查询 SpecRegistry 补偿。
        //     与 GsoeEvolutionEngine::publish_evolution_event 模式一致。
        // WHY 在所有校验通过后才发布:确保事件语义 truthful(注册确实成功),
        //     避免发布"虚假成功"事件误导下游
        if let Some(bus) = &self.event_bus {
            // WHY name.clone():event 构造克隆 name(后续 P1-3 快照更新仍需 name),
            //     失败日志与快照共享同一原始 name 所有权。
            let name_for_log = name.clone();
            let event = NexusEvent::SpecRegistered {
                metadata: EventMetadata::new("gsoe-evolution"),
                spec_name: name.clone(),
                spec_version: version,
                parent_version: parent,
                source: source.to_string(),
            };
            if let Err(e) = bus.publish_blocking(event) {
                tracing::warn!(
                    error = %e,
                    spec_name = %name_for_log,
                    spec_version = version,
                    "发布 SpecRegistered 事件失败"
                );
            }
        }

        Ok(version)
    }
}

impl Default for SpecRegistry {
    fn default() -> Self {
        Self::new()
    }
}
