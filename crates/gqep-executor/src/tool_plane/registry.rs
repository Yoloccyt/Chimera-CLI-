//! Tool registry — name resolution and duplicate rejection.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nexus_contracts::spec::tool_access::{AccessSet, ResourceRef};
use nexus_contracts::tool_plan::SideEffectDecl;

use super::types::{ToolDescriptor, ToolError, ToolProvider};

/// Immutable-ish registry populated at composition time.
///
/// WHY no `Debug`: `Arc<dyn ToolProvider>` is not Debug; printing the registry
/// would require a provider-specific dump that adds no diagnostic value.
#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<String, (Arc<dyn ToolProvider>, Arc<ToolDescriptor>)>,
}

impl ToolRegistry {
    /// Empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register all tools of one provider atomically.
    ///
    /// Registration is all-or-nothing: any duplicate, provider-id mismatch or
    /// empty descriptor list rejects the whole provider and leaves the registry
    /// unchanged. This prevents half-registered providers that fail at call time.
    pub fn register(&mut self, provider: Arc<dyn ToolProvider>) -> Result<(), ToolError> {
        let provider_id = provider.provider_id();
        if provider_id.is_empty() {
            return Err(ToolError::InvalidArgs("provider id is empty".into()));
        }
        let descriptors = provider.descriptors();
        if descriptors.is_empty() {
            return Err(ToolError::InvalidArgs(format!(
                "provider {provider_id} exposes no tools"
            )));
        }

        let mut batch_names = HashSet::with_capacity(descriptors.len());
        for descriptor in &descriptors {
            if descriptor.name.is_empty() {
                return Err(ToolError::InvalidArgs(format!(
                    "provider {provider_id} has an empty tool name"
                )));
            }
            if descriptor.provider != provider_id {
                return Err(ToolError::InvalidArgs(format!(
                    "tool {} declares provider {} but provider id is {provider_id}",
                    descriptor.name, descriptor.provider
                )));
            }
            if self.tools.contains_key(&descriptor.name) || !batch_names.insert(&descriptor.name) {
                return Err(ToolError::InvalidArgs(format!(
                    "duplicate tool name: {}",
                    descriptor.name
                )));
            }
        }

        for descriptor in descriptors {
            let name = descriptor.name.clone();
            self.tools
                .insert(name, (Arc::clone(&provider), Arc::new(descriptor)));
        }
        Ok(())
    }

    /// Resolve a tool name to its provider + descriptor.
    ///
    /// WHY the descriptor is shared behind an `Arc` rather than returned by
    /// value: `resolve` sits on every tool call's hot path, and `ToolDescriptor`
    /// owns four `String`s — a by-value return allocated all four again per
    /// call (measured `llm_diag_resolve_hit` 134.29 ns vs a `miss` at 14.72 ns,
    /// i.e. ~120 ns of pure allocator work per call). Registration is composition
    /// time, so moving the copy there costs nothing on the hot path.
    /// `resolve` 返回的 `Arc` 一律指向 `register` 时那一个描述符，永不重建。
    #[must_use]
    pub fn resolve(&self, tool: &str) -> Option<(Arc<dyn ToolProvider>, Arc<ToolDescriptor>)> {
        self.tools.get(tool).cloned()
    }

    /// Resolve the effective resources for one concrete invocation.
    ///
    /// Explicit descriptor declarations are authoritative. Unknown declarations may
    /// be narrowed from well-known path arguments; malformed input stays Unknown.
    #[must_use]
    pub fn access_for(&self, tool: &str, args_json: &str) -> AccessSet {
        let Some((_, descriptor)) = self.resolve(tool) else {
            return AccessSet::unknown();
        };
        if !descriptor.access.has_unknown() {
            return descriptor.access.clone();
        }
        let Ok(args) = serde_json::from_str::<serde_json::Value>(args_json) else {
            return AccessSet::unknown();
        };
        let Some(args) = args.as_object() else {
            return AccessSet::unknown();
        };
        let mut access = AccessSet::default();
        let mut found_path = false;
        for key in ["path", "source", "destination"] {
            let Some(path) = args.get(key).and_then(serde_json::Value::as_str) else {
                continue;
            };
            found_path = true;
            let resource = ResourceRef::path(path);
            let write = descriptor.side_effect == SideEffectDecl::Write
                || (key == "destination"
                    && ["copy", "move", "create", "append"].iter().any(|verb| {
                        tool.rsplit('.')
                            .next()
                            .is_some_and(|leaf| leaf.contains(verb))
                    }))
                || (key == "source"
                    && ["delete", "move"].iter().any(|verb| {
                        tool.rsplit('.')
                            .next()
                            .is_some_and(|leaf| leaf.contains(verb))
                    }));
            if write {
                access.insert_write(resource);
            } else {
                access.insert_read(resource);
            }
        }
        if found_path {
            access
        } else {
            AccessSet::unknown()
        }
    }

    /// All descriptors, sorted by name for deterministic listing/tests.
    ///
    /// Deliberately still owned: this is the cold listing path (`chimera tool
    /// list`, tests, benches), and handing out `Arc` here would push the
    /// sharing decision onto every caller that only wants to print a table.
    #[must_use]
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        let mut out: Vec<ToolDescriptor> = self
            .tools
            .values()
            .map(|(_, descriptor)| descriptor.as_ref().clone())
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Number of registered tools.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// 指定 provider 的全部 descriptor 中声明 `max_concurrency > 0` 的最小值。
    ///
    /// WHY（P-11 注册期确定性化）：scheduler 的首 acquire 路径只能看到**单个**
    /// descriptor 的声明，同一 provider 多 descriptor 声明值不一致时容量由
    /// 首达调用方决定（scheduler.rs 登记的已知偏差）。本方法在注册期给出
    /// 聚合视图（取 min），与调用顺序无关；无任何声明（全 0）⇒ `None`，
    /// 调用方回落 config 额度（向后兼容）。
    #[must_use]
    pub fn provider_min_concurrency(&self, provider: &str) -> Option<usize> {
        self.tools
            .values()
            .map(|(_, descriptor)| descriptor.as_ref())
            .filter(|descriptor| descriptor.provider == provider)
            .map(|descriptor| descriptor.max_concurrency)
            .filter(|declared| *declared > 0)
            .min()
    }

    /// Provider-level RPS/burst aggregate. The most restrictive active
    /// declaration wins; no active declaration means rate limiting is disabled.
    #[must_use]
    pub fn provider_rate_limit(&self, provider: &str) -> Option<(u32, u32)> {
        let mut rates = self
            .tools
            .values()
            .map(|(_, descriptor)| descriptor.as_ref())
            .filter(|descriptor| descriptor.provider == provider)
            .filter(|descriptor| descriptor.max_rps > 0 && descriptor.max_burst > 0)
            .map(|descriptor| (descriptor.max_rps, descriptor.max_burst));
        let first = rates.next()?;
        Some(rates.fold(first, |(rps, burst), (next_rps, next_burst)| {
            (rps.min(next_rps), burst.min(next_burst))
        }))
    }

    /// Whether the registry is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}
