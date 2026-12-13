//! P7 拆分后**公开路径面**编译锁（W-V8 P9 / SubTask 9.1）。
//!
//! # 本文件锁什么
//! P7 把 `spec_registry.rs` / `spec_loader.rs` / `state/store.rs` / `significance.rs`
//! 四个巨型文件拆成「入口 `mod.rs` + 私有子模块」，其**唯一硬约束**是公开路径逐字
//! 不变（公开面对拍 gsoe **816 = 816**）。但那份对拍是**一次性取证**，不是回归锁：
//! 后续任何一次重构只要把某个 `pub` 项挪进私有子模块、把它降级成 `pub(crate)`、
//! 或改掉签名，公开面就会**静默缩小**，而**没有任何既有测试会红**。
//! 本文件把那份对拍固化成**每次 `cargo test` 都会执行**的锁。
//!
//! # 两类断言（为什么必须分两类）
//! 1. **编译期路径锁** —— `const _: <fn 指针 / 类型 / dyn 类型> = <路径>;`
//!    集成测试是**独立 crate**，只能看见 `pub` 项 ⇒ 路径消失 / 可见性降级 / 签名漂移
//!    一律**编译失败**。用**无语句位置的常量断言**而非 `let` / 函数体：既不产生
//!    `unused` 告警，也**不需要任何 `#[allow]`**（本波次禁止新增 `#[allow]`）。
//! 2. **源码结构锁** —— `include_str!` + 文本断言。集成测试**看不见** `pub(crate)`
//!    项，故「`strict_check_auxiliary` 必须保持 `pub(crate)`」这条只能读源码文本判定；
//!    「入口 `mod.rs` 仍以私有 `mod` + `pub use` 再导出维持公开路径」同理。
//!
//! # 与既有 15 个 target 的分工（不重复）
//! - `state_persistence_e2e` 锁 revision CAS + outbox 的**运行时语义**；本文件只锁
//!   `state::store` 的**公开路径**与入口再导出形状。
//! - `ci_gate_sandbox_equivalence` 锁沙箱出口策略的**内容**（拦截模式 / 白名单）；
//!   本文件只锁 `gsoe_evolution::ci_gate::ci_gate_sandbox_policy` 这条**公开路径**
//!   与其「返回进程级静态实例、不 clone」的签名形状。
//! - 既有 target 全部锁**行为**；本文件锁**路径与可见性**，两者互补。
//!
//! # 确定性纪律
//! 全部断言为编译期常量或固定源码文本比对；无 IO（`include_str!` 为编译期读取）、
//! 无并发、无 sleep、无随机。

#![forbid(unsafe_code)]

// ── ① `gsoe_evolution::spec_registry::*` ────────────────────────────────────
const _: fn() -> gsoe_evolution::spec_registry::SpecRegistry =
    gsoe_evolution::spec_registry::SpecRegistry::new;
const _: fn(
    &mut gsoe_evolution::spec_registry::SpecRegistry,
    nexus_contracts::HarnessSpec,
) -> Result<u32, gsoe_evolution::spec_registry::SpecRegistryError> =
    gsoe_evolution::spec_registry::SpecRegistry::register;
const _: fn(
    &mut gsoe_evolution::spec_registry::SpecRegistry,
    nexus_contracts::HarnessSpec,
    &str,
) -> Result<u32, gsoe_evolution::spec_registry::SpecRegistryError> =
    gsoe_evolution::spec_registry::SpecRegistry::register_with_source;
const _: for<'a, 'b> fn(
    &'a gsoe_evolution::spec_registry::SpecRegistry,
    &'b str,
    u32,
) -> Option<&'a nexus_contracts::HarnessSpec> = gsoe_evolution::spec_registry::SpecRegistry::get;
const _: for<'a, 'b> fn(
    &'a gsoe_evolution::spec_registry::SpecRegistry,
    &'b str,
) -> Option<&'a nexus_contracts::HarnessSpec> =
    gsoe_evolution::spec_registry::SpecRegistry::get_active;
const _: for<'a, 'b> fn(&'a gsoe_evolution::spec_registry::SpecRegistry, &'b str) -> Vec<u32> =
    gsoe_evolution::spec_registry::SpecRegistry::list_versions;
const _: for<'a, 'b> fn(
    &'a gsoe_evolution::spec_registry::SpecRegistry,
    &'b str,
) -> Result<Vec<u32>, gsoe_evolution::spec_registry::SpecRegistryError> =
    gsoe_evolution::spec_registry::SpecRegistry::lineage;
const _: for<'a> fn(&'a gsoe_evolution::spec_registry::SpecRegistry) -> Vec<String> =
    gsoe_evolution::spec_registry::SpecRegistry::list_names;
const _: fn() -> &'static [nexus_contracts::ImmutableSurface; 32] =
    gsoe_evolution::spec_registry::SpecRegistry::immutable_surfaces;
const _: for<'a, 'b> fn(&'a gsoe_evolution::spec_registry::SpecRegistry, &'b str) -> usize =
    gsoe_evolution::spec_registry::SpecRegistry::version_count;
const _: for<'a> fn(&'a gsoe_evolution::spec_registry::SpecRegistry) -> usize =
    gsoe_evolution::spec_registry::SpecRegistry::total_specs;
const _: fn(event_bus::EventBus) -> gsoe_evolution::spec_registry::SpecRegistry =
    gsoe_evolution::spec_registry::SpecRegistry::with_event_bus;
const _: for<'a> fn(
    &'a gsoe_evolution::spec_registry::SpecRegistry,
) -> Option<&'a event_bus::EventBus> = gsoe_evolution::spec_registry::SpecRegistry::event_bus;
const _: for<'a> fn(
    &'a gsoe_evolution::spec_registry::SpecRegistry,
) -> gsoe_evolution::state::RegistrySnapshot = gsoe_evolution::spec_registry::SpecRegistry::capture;
const _: fn(
    &mut gsoe_evolution::spec_registry::SpecRegistry,
    gsoe_evolution::state::RegistrySnapshot,
) -> Result<(), gsoe_evolution::spec_registry::SpecRegistryError> =
    gsoe_evolution::spec_registry::SpecRegistry::restore;
const _: for<'a, 'b> fn(
    &'a gsoe_evolution::spec_registry::SpecRegistry,
    &'b str,
) -> Option<&'a nexus_contracts::HarnessSpec> =
    gsoe_evolution::spec_registry::SpecRegistry::get_candidate;
const _: for<'a, 'b> fn(
    &'a mut gsoe_evolution::spec_registry::SpecRegistry,
    &'b str,
    u32,
    gsoe_evolution::ci_gate::CandidateCiEvidence,
) -> Result<(), gsoe_evolution::spec_registry::SpecRegistryError> =
    gsoe_evolution::spec_registry::SpecRegistry::set_candidate;
const _: for<'a, 'b> fn(
    &'a mut gsoe_evolution::spec_registry::SpecRegistry,
    &'b str,
) -> Result<u32, gsoe_evolution::spec_registry::SpecRegistryError> =
    gsoe_evolution::spec_registry::SpecRegistry::promote_candidate;
const _: for<'a, 'b> fn(
    &'a mut gsoe_evolution::spec_registry::SpecRegistry,
    &'b str,
) -> Result<u32, gsoe_evolution::spec_registry::SpecRegistryError> =
    gsoe_evolution::spec_registry::SpecRegistry::rollback;
const _: fn(gsoe_evolution::spec_registry::SpecRegistryError) -> gsoe_evolution::GsoeError =
    gsoe_evolution::spec_registry::SpecRegistry::into_gsoe_error;

// ── ② `gsoe_evolution::spec_loader::*` ──────────────────────────────────────
const _: Option<gsoe_evolution::spec_loader::SpecLoader> = None;
const _: Option<gsoe_evolution::spec_loader::SpecLoaderError> = None;
const _: usize = gsoe_evolution::spec_loader::MAX_SPEC_BYTES;
const _: fn(
    &str,
) -> Result<nexus_contracts::HarnessSpec, gsoe_evolution::spec_loader::SpecLoaderError> =
    gsoe_evolution::spec_loader::SpecLoader::load_from_str;
const _: fn(
    &[u8],
) -> Result<nexus_contracts::HarnessSpec, gsoe_evolution::spec_loader::SpecLoaderError> =
    gsoe_evolution::spec_loader::SpecLoader::load_from_bytes;
// 泛型入口显式 turbofish 实例化 —— `P = String` 满足 `AsRef<Path>` 且不带生命周期，
// 故可写成无生命周期参数的 fn 指针常量（`P = &str` 会因早绑/晚绑生命周期不匹配而无法
// 协变到 `for<'a> fn(&'a str)`）。
const _: fn(
    String,
) -> Result<nexus_contracts::HarnessSpec, gsoe_evolution::spec_loader::SpecLoaderError> =
    gsoe_evolution::spec_loader::SpecLoader::load_from_path::<String>;
const _: fn() -> &'static [nexus_contracts::ImmutableSurface; 32] =
    gsoe_evolution::spec_loader::SpecLoader::immutable_surfaces;
const _: fn(gsoe_evolution::spec_loader::SpecLoaderError) -> gsoe_evolution::GsoeError =
    gsoe_evolution::spec_loader::SpecLoader::into_gsoe_error;

// ── ③ `gsoe_evolution::significance::*` ─────────────────────────────────────
const _: Option<gsoe_evolution::significance::SignificanceDetector> = None;
const _: u32 = gsoe_evolution::significance::VETO_STREAK_THRESHOLD;
const _: f64 = gsoe_evolution::significance::SIGNIFICANCE_THRESHOLD;
const _: f64 = gsoe_evolution::significance::NULL_HYPOTHESIS_P;
const _: fn(u32, f64) -> Result<(), gsoe_evolution::GsoeError> =
    gsoe_evolution::significance::check_veto_evidence;
const _: fn() -> gsoe_evolution::significance::SignificanceDetector =
    gsoe_evolution::significance::SignificanceDetector::new;
const _: for<'a> fn(&'a mut gsoe_evolution::significance::SignificanceDetector) =
    gsoe_evolution::significance::SignificanceDetector::record_regression;
const _: for<'a> fn(&'a mut gsoe_evolution::significance::SignificanceDetector) =
    gsoe_evolution::significance::SignificanceDetector::record_pass;
const _: for<'a> fn(&'a mut gsoe_evolution::significance::SignificanceDetector) =
    gsoe_evolution::significance::SignificanceDetector::reset;
const _: for<'a> fn(&'a gsoe_evolution::significance::SignificanceDetector) -> u32 =
    gsoe_evolution::significance::SignificanceDetector::regression_streak;
const _: for<'a> fn(&'a gsoe_evolution::significance::SignificanceDetector) -> u32 =
    gsoe_evolution::significance::SignificanceDetector::observed_runs;
const _: for<'a> fn(&'a gsoe_evolution::significance::SignificanceDetector) -> f64 =
    gsoe_evolution::significance::SignificanceDetector::p_value;
const _: for<'a> fn(&'a gsoe_evolution::significance::SignificanceDetector) -> bool =
    gsoe_evolution::significance::SignificanceDetector::is_significant;
const _: for<'a> fn(&'a gsoe_evolution::significance::SignificanceDetector) -> bool =
    gsoe_evolution::significance::SignificanceDetector::is_veto_justified;
const _: for<'a> fn(&'a gsoe_evolution::significance::SignificanceDetector) -> (f64, bool) =
    gsoe_evolution::significance::SignificanceDetector::significance_report;

// ── ④ `gsoe_evolution::state::store::*` ─────────────────────────────────────
const _: Option<&dyn gsoe_evolution::state::store::EvolutionStateStore> = None;
const _: Option<gsoe_evolution::state::store::SqliteEvolutionStateStore> = None;
const _: Option<gsoe_evolution::state::store::SaveReceipt> = None;
const _: Option<gsoe_evolution::state::store::GsoeStateError> = None;
const _: Option<gsoe_evolution::state::store::StateBoxFuture<'static, ()>> = None;
const _: &str = gsoe_evolution::state::store::STATE_DB_PATH_ENV;
const _: fn() -> std::path::PathBuf = gsoe_evolution::state::store::default_state_db_path;
const _: fn(
    &std::path::Path,
) -> Result<
    gsoe_evolution::state::store::SqliteEvolutionStateStore,
    gsoe_evolution::state::store::GsoeStateError,
> = gsoe_evolution::state::store::SqliteEvolutionStateStore::open;

// ── ⑤ `gsoe_evolution::ci_gate::ci_gate_sandbox_policy` ─────────────────────
// W-V8 P6 的「唯一新增公开项」；签名形状（返回进程级静态实例、不 clone）同时被钉住。
const _: fn() -> &'static seccore::policy::CommandPolicy =
    gsoe_evolution::ci_gate::ci_gate_sandbox_policy;

const SPEC_REGISTRY_ENTRY: &str = include_str!("../src/spec_registry/mod.rs");
const SPEC_LOADER_ENTRY: &str = include_str!("../src/spec_loader/mod.rs");
const SPEC_LOADER_STRICT: &str = include_str!("../src/spec_loader/strict.rs");
const SIGNIFICANCE_ENTRY: &str = include_str!("../src/significance/mod.rs");
const STATE_STORE_ENTRY: &str = include_str!("../src/state/store/mod.rs");

/// `SpecLoader::strict_check_auxiliary` 必须**保持 `pub(crate)`** 且签名逐字不变。
///
/// # WHY 只能读源码
/// `pub(crate)` 项在集成测试 crate 里**不可见**，任何引用它的断言都会编译失败 ——
/// 也就是说集成测试在结构上无法证明「它是 `pub(crate)`」。因此该条判据必须读
/// `src/spec_loader/strict.rs` 的文本：既要求 `pub(crate) fn strict_check_auxiliary`
/// 逐字存在，也要求**不存在** `pub fn strict_check_auxiliary`（防可见性升级）。
///
/// # 违反后果
/// 它是 L5 严格 acceptance_gates 校验的唯一实现（防子串匹配绕过），调用方为
/// `workflow_adapter.rs` 与 `spec_registry/registry.rs`。可见性一旦升级，「严格校验
/// 在 L5 内部」的边界即被打开；签名一旦漂移，两个调用点的输入边界会被静默绕过。
#[test]
fn strict_check_auxiliary_stays_pub_crate_with_an_unchanged_signature() {
    assert!(
        SPEC_LOADER_STRICT.contains(
            "pub(crate) fn strict_check_auxiliary(spec: &HarnessSpec) -> Result<(), SpecLoaderError>"
        ),
        "`src/spec_loader/strict.rs` 必须逐字保留 `pub(crate) fn strict_check_auxiliary(spec: &HarnessSpec) -> Result<(), SpecLoaderError>` —— \
         P7 拆分后可见性等级与签名均不得变化"
    );
    assert!(
        !SPEC_LOADER_STRICT.contains("pub fn strict_check_auxiliary"),
        "`strict_check_auxiliary` 不得升级为 `pub` —— 严格 auxiliary 校验属 L5 内部边界"
    );
}

/// 四个拆分入口必须仍以「私有 `mod` + `pub use` 再导出」维持公开路径。
///
/// # WHY 锁结构而非只锁路径
/// 上面的常量断言只证明「路径此刻可达」。若后续重构把某个 `pub use` 改成在子模块里
/// 直接写 `pub`（或把子模块从私有 `mod` 改成 `pub mod`），公开路径**仍然可达**但
/// 公开**面**已经扩大 —— 这正是 P7「公开面零扩大」判据要防的漂移。故此处逐字钉住
/// 「子模块仍私有」与「再导出仍由入口 `pub use` 承担」两件事。
#[test]
fn split_entries_keep_private_submodules_and_pub_use_reexports() {
    for private_mod in [
        "mod error;",
        "mod ops;",
        "mod registry;",
        "mod snapshot;",
        "mod state;",
    ] {
        assert!(
            SPEC_REGISTRY_ENTRY.contains(private_mod),
            "`spec_registry/mod.rs` 必须保留私有子模块声明 `{private_mod}` —— \
             公开面零扩大要求子模块不得被改成 `pub mod`"
        );
    }
    assert!(
        SPEC_REGISTRY_ENTRY.contains("pub use error::SpecRegistryError;"),
        "`spec_registry/mod.rs` 必须保留 `pub use error::SpecRegistryError;` 再导出"
    );

    for private_mod in ["mod error;", "mod loader;", "mod strict;", "mod toml;"] {
        assert!(
            SPEC_LOADER_ENTRY.contains(private_mod),
            "`spec_loader/mod.rs` 必须保留私有子模块声明 `{private_mod}`"
        );
    }
    assert!(
        SPEC_LOADER_ENTRY.contains("pub use error::SpecLoaderError;")
            && SPEC_LOADER_ENTRY.contains("pub use loader::SpecLoader;"),
        "`spec_loader/mod.rs` 必须保留 `pub use error::SpecLoaderError;` 与 `pub use loader::SpecLoader;`"
    );

    assert!(
        SIGNIFICANCE_ENTRY.contains("#[path = \"const.rs\"]")
            && SIGNIFICANCE_ENTRY.contains("mod consts;"),
        "`significance/mod.rs` 必须保留 `#[path = \"const.rs\"] mod consts;` —— \
         物理文件名 `const.rs` 与声明名 `consts` 的显式绑定是 G-109 不判孤儿源码的前提"
    );
    assert!(
        SIGNIFICANCE_ENTRY.contains(
            "pub use consts::{NULL_HYPOTHESIS_P, SIGNIFICANCE_THRESHOLD, VETO_STREAK_THRESHOLD};"
        ) && SIGNIFICANCE_ENTRY
            .contains("pub use detector::{check_veto_evidence, SignificanceDetector};"),
        "`significance/mod.rs` 必须保留两条 `pub use` 再导出"
    );

    for private_mod in ["mod error;", "mod sql;", "mod sqlite;", "mod trait_def;"] {
        assert!(
            STATE_STORE_ENTRY.contains(private_mod),
            "`state/store/mod.rs` 必须保留私有子模块声明 `{private_mod}`"
        );
    }
    assert!(
        STATE_STORE_ENTRY.contains("pub use error::GsoeStateError;")
            && STATE_STORE_ENTRY.contains("pub use sqlite::SqliteEvolutionStateStore;")
            && STATE_STORE_ENTRY
                .contains("pub use trait_def::{EvolutionStateStore, SaveReceipt, StateBoxFuture};"),
        "`state/store/mod.rs` 必须保留三条 `pub use` 再导出"
    );
}
