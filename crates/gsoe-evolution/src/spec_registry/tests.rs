use super::*;
use crate::ci_gate::CandidateCiEvidence;
use crate::error::GsoeError;
use event_bus::EventBus;
use nexus_contracts::{ContractSpec, HarnessMeta, HopSpec, RetryPolicy};
use nexus_contracts::{HarnessSpecError, ImmutableSurface};
use nexus_events::NexusEvent;
use std::sync::Arc;

// ============================================================
// 测试辅助函数
// ============================================================

/// 构造一个最小合法 spec（用于测试）
///
/// WHY 手动构造而非 SpecLoader::load_from_str: 单元测试需精确控制
/// meta.version / parent 字段以测试谱系逻辑，SpecLoader 需 TOML 字符串
/// 较繁琐。直接构造 HarnessSpec 更清晰
fn make_spec(name: &str, version: u32, parent: Option<u32>) -> HarnessSpec {
    HarnessSpec {
        meta: HarnessMeta {
            name: name.to_string(),
            version,
            immutable: false,
            parent,
            task_type: None,
        },
        contracts: vec![ContractSpec {
            name: "no_panic".to_string(),
            property: "fuzz_target_must_not_panic".to_string(),
            description: None,
            from: None,
            to: None,
            fields: vec![],
        }],
        hops: vec![HopSpec {
            name: "generate_input".to_string(),
            input_type: None,
            output_type: None,
            contracts: vec!["no_panic".to_string()],
            description: None,
            order: vec!["Architect.propose".to_string()],
            on_veto: None,
            fallback: None,
        }],
        retry: RetryPolicy::default(),
        auxiliary: Some(
            "acceptance_gates = [\"tests_pass\", \"bench_no_regression\", \"invariants_clean\", \"redline_scan_clean\"]"
                .to_string(),
        ),
    }
}

/// 构造一个不可进化 spec（meta.immutable = true）
fn make_immutable_spec(name: &str, version: u32) -> HarnessSpec {
    let mut spec = make_spec(name, version, None);
    spec.meta.immutable = true;
    spec
}

async fn verified_candidate(spec: &HarnessSpec) -> (Arc<tempfile::TempDir>, CandidateCiEvidence) {
    use crate::ci_gate::CandidateBinding;
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    std::fs::write(workspace.path().join("source.rs"), "pub fn candidate() {}").unwrap();
    let binding = CandidateBinding::materialize_for_test(spec, Arc::clone(&workspace))
        .await
        .unwrap();
    let evidence = CandidateCiEvidence::from_test_binding(spec, binding)
        .await
        .unwrap();
    (workspace, evidence)
}

async fn set_verified_candidate(
    registry: &mut SpecRegistry,
    name: &str,
    version: u32,
) -> Result<(), SpecRegistryError> {
    let spec = registry.get(name, version).unwrap().clone();
    let (_workspace, evidence) = verified_candidate(&spec).await;
    registry.set_candidate(name, version, evidence)
}

#[test]
fn test_a8_registry_enforces_serialized_byte_budget() {
    let mut exact = make_spec("exact-budget", 1, None);
    exact.hops[0].description = Some(String::new());
    let current = toml::to_string(&exact).unwrap().len();
    exact.hops[0].description = Some("x".repeat(crate::spec_loader::MAX_SPEC_BYTES - current));
    assert_eq!(
        toml::to_string(&exact).unwrap().len(),
        crate::spec_loader::MAX_SPEC_BYTES
    );
    assert!(SpecRegistry::new().register(exact).is_ok());

    let mut oversized = make_spec("over-budget", 1, None);
    oversized.hops[0].description = Some(String::new());
    let current = toml::to_string(&oversized).unwrap().len();
    oversized.hops[0].description =
        Some("x".repeat(crate::spec_loader::MAX_SPEC_BYTES + 1 - current));
    assert!(matches!(
        SpecRegistry::new().register(oversized),
        Err(SpecRegistryError::SerializedSpecTooLarge { .. })
    ));
}

#[tokio::test]
async fn test_a8_candidate_requires_newer_descendant_and_ci_evidence() {
    use crate::ci_gate::CiGateResult;
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 3, Some(1)))
        .unwrap();
    let v2 = make_spec("quest-parse", 2, Some(1));
    let (_workspace, evidence) = verified_candidate(&v2).await;
    registry.set_candidate("quest-parse", 2, evidence).unwrap();
    registry.promote_candidate("quest-parse").unwrap();

    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 2);
    let sibling = make_spec("quest-parse", 3, Some(1));
    let (_workspace, evidence) = verified_candidate(&sibling).await;
    assert!(matches!(
        registry.set_candidate("quest-parse", 3, evidence),
        Err(SpecRegistryError::CandidateNotDescendant { .. })
    ));
    let older = make_spec("quest-parse", 1, None);
    let (_workspace, evidence) = verified_candidate(&older).await;
    assert!(matches!(
        registry.set_candidate("quest-parse", 1, evidence),
        Err(SpecRegistryError::CandidateNotDescendant { .. })
    ));
    assert!(CandidateCiEvidence::from_ci_result(CiGateResult::passed()).is_err());
}

#[tokio::test]
async fn test_a8_promote_rechecks_workspace_and_preserves_active_on_failure() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    let candidate = make_spec("quest-parse", 2, Some(1));
    registry.register(candidate.clone()).unwrap();
    let (workspace, evidence) = verified_candidate(&candidate).await;
    let source = workspace.path().join("source.rs");
    registry.set_candidate("quest-parse", 2, evidence).unwrap();
    // 证据捕获后新增文件也必须使 promote 复核失败。
    std::fs::write(&source, "fn source() { /* changed */ }").unwrap();

    let result = registry.promote_candidate("quest-parse");
    assert!(
        matches!(
            result,
            Err(SpecRegistryError::CandidateEvidenceMismatch { .. })
        ),
        "工作树漂移后 promote 必须拒绝: {result:?}"
    );
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 1);
}

// ============================================================
// register 成功路径测试
// ============================================================

#[test]
fn test_register_initial_version_succeeds() {
    let mut registry = SpecRegistry::new();
    let spec = make_spec("quest-parse", 1, None);
    let version = registry.register(spec).expect("初始版本应注册成功");
    assert_eq!(version, 1);
}

#[test]
fn test_register_initial_version_sets_active() {
    let mut registry = SpecRegistry::new();
    let spec = make_spec("quest-parse", 1, None);
    registry.register(spec).unwrap();

    // 初始版本应自动设为 active
    let active = registry.get_active("quest-parse");
    assert!(active.is_some());
    assert_eq!(active.unwrap().meta.version, 1);
}

#[test]
fn test_register_child_version_does_not_change_active() {
    let mut registry = SpecRegistry::new();
    // 注册 v1（初始版本，设为 active）
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    // 注册 v2（parent=1，不应改变 active）
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();

    // active 仍应为 1
    let active = registry.get_active("quest-parse").unwrap();
    assert_eq!(active.meta.version, 1);
}

#[test]
fn test_register_multiple_specs_independent() {
    let mut registry = SpecRegistry::new();
    registry.register(make_spec("spec-a", 1, None)).unwrap();
    registry.register(make_spec("spec-b", 1, None)).unwrap();

    assert_eq!(registry.total_specs(), 2);
    assert_eq!(registry.list_names().len(), 2);
}

// ============================================================
// register 错误路径测试
// ============================================================

#[test]
fn test_register_rejects_version_conflict() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();

    // 重复注册 (name, version) 应失败
    let result = registry.register(make_spec("quest-parse", 1, None));
    match result {
        Err(SpecRegistryError::VersionConflict { name, version }) => {
            assert_eq!(name, "quest-parse");
            assert_eq!(version, 1);
        }
        other => panic!("期望 VersionConflict，实际: {:?}", other),
    }
}

#[test]
fn test_register_rejects_missing_parent() {
    let mut registry = SpecRegistry::new();
    // parent=5 但 v5 未注册
    let result = registry.register(make_spec("quest-parse", 6, Some(5)));
    match result {
        Err(SpecRegistryError::ParentMissing { name, parent }) => {
            assert_eq!(name, "quest-parse");
            assert_eq!(parent, 5);
        }
        other => panic!("期望 ParentMissing，实际: {:?}", other),
    }
}

#[test]
fn test_register_rejects_immutable_overwrite() {
    let mut registry = SpecRegistry::new();
    // 注册不可进化 v1
    registry
        .register(make_immutable_spec("quest-parse", 1))
        .unwrap();

    // 尝试注册 v2 应被拒绝（旧版本 immutable=true）
    let result = registry.register(make_spec("quest-parse", 2, Some(1)));
    match result {
        Err(SpecRegistryError::ImmutableSpecOverwrite { name }) => {
            assert_eq!(name, "quest-parse");
        }
        other => panic!("期望 ImmutableSpecOverwrite，实际: {:?}", other),
    }
}

#[test]
fn test_register_rejects_validation_failure() {
    let mut registry = SpecRegistry::new();
    // version=0 违反 validate() 的 InvalidVersion 规则
    let mut bad_spec = make_spec("quest-parse", 0, None);
    // 重新设置 meta.version
    bad_spec.meta.version = 0;

    let result = registry.register(bad_spec);
    match result {
        Err(SpecRegistryError::ValidationFailed(HarnessSpecError::InvalidVersion)) => {}
        other => panic!("期望 ValidationFailed(InvalidVersion)，实际: {:?}", other),
    }
}

#[test]
fn test_register_rejects_empty_meta_name() {
    let mut registry = SpecRegistry::new();
    let mut bad_spec = make_spec("", 1, None);
    bad_spec.meta.name = String::new();

    let result = registry.register(bad_spec);
    match result {
        Err(SpecRegistryError::ValidationFailed(HarnessSpecError::EmptyMetaName)) => {}
        other => panic!("期望 ValidationFailed(EmptyMetaName)，实际: {:?}", other),
    }
}

// ============================================================
// get / get_active 查询测试
// ============================================================

#[test]
fn test_get_returns_spec_by_name_and_version() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();

    let v1 = registry.get("quest-parse", 1).unwrap();
    let v2 = registry.get("quest-parse", 2).unwrap();
    assert_eq!(v1.meta.version, 1);
    assert_eq!(v2.meta.version, 2);
}

#[test]
fn test_get_returns_none_for_unknown_name() {
    let registry = SpecRegistry::new();
    assert!(registry.get("unknown", 1).is_none());
}

#[test]
fn test_get_returns_none_for_unknown_version() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    assert!(registry.get("quest-parse", 99).is_none());
}

#[test]
fn test_get_active_returns_none_for_unregistered() {
    let registry = SpecRegistry::new();
    assert!(registry.get_active("unregistered").is_none());
}

// ============================================================
// A/B 测试: set_candidate / promote_candidate
// ============================================================

#[tokio::test]
async fn test_set_candidate_succeeds_for_registered_spec() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();

    let result = set_verified_candidate(&mut registry, "quest-parse", 2).await;
    assert!(result.is_ok());
    assert_eq!(
        registry.get_candidate("quest-parse").unwrap().meta.version,
        2
    );
}

#[tokio::test]
async fn test_set_candidate_rejects_unregistered_version() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();

    let missing = make_spec("quest-parse", 99, Some(1));
    let (_workspace, evidence) = verified_candidate(&missing).await;
    let result = registry.set_candidate("quest-parse", 99, evidence);
    match result {
        Err(SpecRegistryError::SpecNotFound { name, version }) => {
            assert_eq!(name, "quest-parse");
            assert_eq!(version, 99);
        }
        other => panic!("期望 SpecNotFound，实际: {:?}", other),
    }
}

#[tokio::test]
async fn test_promote_candidate_succeeds() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    set_verified_candidate(&mut registry, "quest-parse", 2)
        .await
        .unwrap();

    let new_active = registry.promote_candidate("quest-parse").unwrap();
    assert_eq!(new_active, 2);

    // active 应更新为 2
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 2);
    // candidate 应被清除
    assert!(registry.get_candidate("quest-parse").is_none());
}

#[test]
fn test_promote_candidate_rejects_when_no_candidate() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();

    let result = registry.promote_candidate("quest-parse");
    match result {
        Err(SpecRegistryError::NoCandidate { name }) => {
            assert_eq!(name, "quest-parse");
        }
        other => panic!("期望 NoCandidate，实际: {:?}", other),
    }
}

#[tokio::test]
async fn test_ab_test_full_lifecycle() {
    let mut registry = SpecRegistry::new();
    // 1. 注册 v1（自动设为 active）
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    // 2. 注册 v2（parent=1）
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    // 3. 设置 v2 为 candidate
    set_verified_candidate(&mut registry, "quest-parse", 2)
        .await
        .unwrap();
    // 4. active=1, candidate=2
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 1);
    assert_eq!(
        registry.get_candidate("quest-parse").unwrap().meta.version,
        2
    );
    // 5. promote candidate → active=2
    registry.promote_candidate("quest-parse").unwrap();
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 2);
    // 6. candidate 已清除
    assert!(registry.get_candidate("quest-parse").is_none());
}

// ============================================================
// rollback 测试
// ============================================================

#[tokio::test]
async fn test_rollback_succeeds_to_parent() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    set_verified_candidate(&mut registry, "quest-parse", 2)
        .await
        .unwrap();
    registry.promote_candidate("quest-parse").unwrap();
    // active = 2

    let rolled_back = registry.rollback("quest-parse").unwrap();
    assert_eq!(rolled_back, 1);
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 1);
}

#[test]
fn test_rollback_rejects_when_no_active() {
    let mut registry = SpecRegistry::new();
    let result = registry.rollback("unregistered");
    match result {
        Err(SpecRegistryError::NoActiveVersion { name }) => {
            assert_eq!(name, "unregistered");
        }
        other => panic!("期望 NoActiveVersion，实际: {:?}", other),
    }
}

#[test]
fn test_rollback_rejects_initial_version() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    // active=1, parent=None → 无法回滚

    let result = registry.rollback("quest-parse");
    match result {
        Err(SpecRegistryError::NoParentToRollback { name, current }) => {
            assert_eq!(name, "quest-parse");
            assert_eq!(current, 1);
        }
        other => panic!("期望 NoParentToRollback，实际: {:?}", other),
    }
}

#[tokio::test]
async fn test_rollback_chain_three_versions() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 3, Some(2)))
        .unwrap();

    // active=1, 设置 v3 为 candidate
    set_verified_candidate(&mut registry, "quest-parse", 3)
        .await
        .unwrap();
    registry.promote_candidate("quest-parse").unwrap();
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 3);

    // 回滚一次 → active=2
    let r1 = registry.rollback("quest-parse").unwrap();
    assert_eq!(r1, 2);

    // 再次回滚 → active=1
    let r2 = registry.rollback("quest-parse").unwrap();
    assert_eq!(r2, 1);

    // 第三次回滚应失败（已是初始版本）
    let result = registry.rollback("quest-parse");
    assert!(matches!(
        result,
        Err(SpecRegistryError::NoParentToRollback { .. })
    ));
}

// ============================================================
// list_versions / lineage / list_names 测试
// ============================================================

#[test]
fn test_list_versions_returns_sorted() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 3, Some(1)))
        .unwrap();

    let versions = registry.list_versions("quest-parse");
    assert_eq!(versions, vec![1, 3]); // 升序
}

#[test]
fn test_a6_registry_rejects_second_root_without_changing_active() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();

    let result = registry.register(make_spec("quest-parse", 3, None));
    assert!(result.is_err(), "同名 spec 不允许第二个根版本");
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 1);
    assert_eq!(registry.list_versions("quest-parse"), vec![1]);
}

#[test]
fn test_a6_registry_rejects_non_monotonic_version() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 3, Some(1)))
        .unwrap();

    let result = registry.register(make_spec("quest-parse", 2, Some(1)));
    assert!(result.is_err(), "新版本必须大于已有最大版本");
    assert_eq!(registry.list_versions("quest-parse"), vec![1, 3]);
    assert_eq!(registry.get_active("quest-parse").unwrap().meta.version, 1);
}

#[test]
fn test_a6_registry_rejects_parent_not_older_than_version() {
    let mut registry = SpecRegistry::new();
    let result = registry.register(make_spec("quest-parse", 2, Some(2)));
    assert!(matches!(
        result,
        Err(SpecRegistryError::ValidationFailed(
            HarnessSpecError::InvalidVersion
        ))
    ));
}

#[test]
fn test_a6_registry_applies_loader_strict_auxiliary_validation() {
    let mut registry = SpecRegistry::new();
    let mut spec = make_spec("quest-parse", 1, None);
    spec.auxiliary = Some(
        "acceptance_gates = [\"tests_pass\", \"bench_no_regression\", \"invariants_clean\", \"redline_scan_clean\", 42]"
            .to_string(),
    );

    let result = registry.register(spec);
    assert!(result.is_err(), "Registry 不得绕过 Loader 严格校验");
    assert_eq!(registry.total_specs(), 0);
    assert!(registry.get_active("quest-parse").is_none());
}

#[test]
fn test_list_versions_empty_for_unregistered() {
    let registry = SpecRegistry::new();
    assert!(registry.list_versions("unknown").is_empty());
}

#[tokio::test]
async fn test_lineage_returns_full_chain() {
    let mut registry = SpecRegistry::new();
    // v1 → v2 → v3 → v4
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 3, Some(2)))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 4, Some(3)))
        .unwrap();

    // 设置 v4 为 active
    set_verified_candidate(&mut registry, "quest-parse", 4)
        .await
        .unwrap();
    registry.promote_candidate("quest-parse").unwrap();

    let lineage = registry.lineage("quest-parse").unwrap();
    assert_eq!(lineage, vec![1, 2, 3, 4]); // 从初始到当前
}

#[test]
fn test_lineage_single_version() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();

    let lineage = registry.lineage("quest-parse").unwrap();
    assert_eq!(lineage, vec![1]);
}

#[test]
fn test_lineage_rejects_unregistered() {
    let registry = SpecRegistry::new();
    let result = registry.lineage("unknown");
    match result {
        Err(SpecRegistryError::NoActiveVersion { name }) => {
            assert_eq!(name, "unknown");
        }
        other => panic!("期望 NoActiveVersion，实际: {:?}", other),
    }
}

#[test]
fn test_list_names_returns_all_registered() {
    let mut registry = SpecRegistry::new();
    registry.register(make_spec("spec-a", 1, None)).unwrap();
    registry.register(make_spec("spec-b", 1, None)).unwrap();
    registry.register(make_spec("spec-c", 1, None)).unwrap();

    let mut names = registry.list_names();
    names.sort();
    assert_eq!(names, vec!["spec-a", "spec-b", "spec-c"]);
}

// ============================================================
// version_count / total_specs 测试
// ============================================================

#[test]
fn test_version_count_zero_for_unregistered() {
    let registry = SpecRegistry::new();
    assert_eq!(registry.version_count("unknown"), 0);
}

#[test]
fn test_version_count_returns_count() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 3, Some(2)))
        .unwrap();

    assert_eq!(registry.version_count("quest-parse"), 3);
}

#[test]
fn test_total_specs_aggregates_across_names() {
    let mut registry = SpecRegistry::new();
    registry.register(make_spec("spec-a", 1, None)).unwrap();
    registry.register(make_spec("spec-a", 2, Some(1))).unwrap();
    registry.register(make_spec("spec-b", 1, None)).unwrap();

    assert_eq!(registry.total_specs(), 3);
}

// ============================================================
// immutable_surfaces 透传测试
// ============================================================

#[test]
fn test_immutable_surfaces_returns_32_variants() {
    // 与 nexus-contracts `ImmutableSurface::all()` 同源：32 = 8 红线 + 18 Critical
    // + 3 不变量 + 2 沙箱/QEEP + 1 验证器（ADR-212 B-P1-5 20→31；C-13/M09
    // 2026-10-25 ShadowBreakerTripped 升入 mpsc 旁路后 31→32；ADR-333 前批 U3
    // 2026-11-22 -CriticalErrorSignatureMatched 后 33→32）。
    let surfaces = SpecRegistry::immutable_surfaces();
    assert_eq!(surfaces.len(), 32);
}

// ============================================================
// into_gsoe_error 转换测试
// ============================================================

#[test]
fn test_into_gsoe_error_preserves_message() {
    let err = SpecRegistryError::NoCandidate {
        name: "test".to_string(),
    };
    let gsoe_err = SpecRegistry::into_gsoe_error(err);
    let msg = gsoe_err.to_string();
    assert!(msg.contains("test"));
    assert!(msg.contains("候选"));
}

// ============================================================
// Default trait 测试
// ============================================================

#[test]
fn test_default_creates_empty_registry() {
    let registry = SpecRegistry::default();
    assert_eq!(registry.total_specs(), 0);
    assert!(registry.list_names().is_empty());
}

// ============================================================
// 复杂场景测试
// ============================================================

#[tokio::test]
async fn test_complex_lineage_with_branches() {
    // 测试分叉谱系：v1 → v2 → v3a / v3b
    // SpecRegistry 允许同一 parent 有多个子版本（A/B 测试场景）
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    // v3a 与 v3b 都以 v2 为 parent
    registry
        .register(make_spec("quest-parse", 3, Some(2)))
        .unwrap();
    // 第二个 v3 不可能（version=3 已用），改用 v4 同样以 v2 为 parent
    registry
        .register(make_spec("quest-parse", 4, Some(2)))
        .unwrap();

    // 设置 v4 为 candidate，promote 为 active
    set_verified_candidate(&mut registry, "quest-parse", 4)
        .await
        .unwrap();
    registry.promote_candidate("quest-parse").unwrap();

    // lineage 应为 1 → 2 → 4（不含 v3，因 v3 不在 active 链上）
    let lineage = registry.lineage("quest-parse").unwrap();
    assert_eq!(lineage, vec![1, 2, 4]);
}

#[test]
fn test_register_independent_specs_with_same_version() {
    // 不同 name 可以有相同的 version 号（version 在 name 内唯一）
    let mut registry = SpecRegistry::new();
    registry.register(make_spec("spec-a", 1, None)).unwrap();
    registry.register(make_spec("spec-b", 1, None)).unwrap();
    registry.register(make_spec("spec-c", 1, None)).unwrap();

    assert_eq!(registry.total_specs(), 3);
    assert_eq!(registry.version_count("spec-a"), 1);
    assert_eq!(registry.version_count("spec-b"), 1);
}

#[tokio::test]
async fn test_promote_candidate_clears_candidate_pointer() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    set_verified_candidate(&mut registry, "quest-parse", 2)
        .await
        .unwrap();
    assert!(registry.get_candidate("quest-parse").is_some());

    registry.promote_candidate("quest-parse").unwrap();
    // candidate 应被清除
    assert!(registry.get_candidate("quest-parse").is_none());
}

// ============================================================
// 不可进化面守护测试（P4-W15.2.3）
// ============================================================

#[test]
fn test_immutable_spec_blocks_all_future_versions() {
    let mut registry = SpecRegistry::new();
    // 注册不可进化 v1
    registry
        .register(make_immutable_spec("critical-rule", 1))
        .unwrap();

    // 任何后续版本都应被拒绝（即使 parent 链合法）
    let result = registry.register(make_spec("critical-rule", 2, Some(1)));
    assert!(matches!(
        result,
        Err(SpecRegistryError::ImmutableSpecOverwrite { .. })
    ));
}

#[test]
fn test_non_immutable_allows_multiple_versions() {
    let mut registry = SpecRegistry::new();
    // 普通 spec 允许多版本
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 3, Some(2)))
        .unwrap();

    assert_eq!(registry.version_count("quest-parse"), 3);
}

#[test]
fn test_immutable_spec_still_readable() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_immutable_spec("critical-rule", 1))
        .unwrap();

    // 不可进化 spec 仍可查询
    let spec = registry.get("critical-rule", 1).unwrap();
    assert!(spec.meta.immutable);
}

// ============================================================
// 防注入保证测试（P4-W15.2.3）
// ============================================================

/// 验证 &self 不变性: 查询方法均为 &self
#[test]
fn test_query_methods_take_immutable_ref() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();

    // 取不可变引用
    let registry_ref: &SpecRegistry = &registry;

    // 在 &SpecRegistry 上调用所有查询方法（编译期保证 &self 签名）
    let _ = registry_ref.get("quest-parse", 1);
    let _ = registry_ref.get_active("quest-parse");
    let _ = registry_ref.get_candidate("quest-parse");
    let _ = registry_ref.list_versions("quest-parse");
    let _ = registry_ref.lineage("quest-parse");
    let _ = registry_ref.list_names();
    let _ = registry_ref.version_count("quest-parse");
    let _ = registry_ref.total_specs();
    let _ = SpecRegistry::immutable_surfaces();
}

/// 验证 register 不修改已存在的 spec（append-only）
#[test]
fn test_register_does_not_modify_existing_specs() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();

    // v1 的内容不应被 v2 注册影响
    let v1 = registry.get("quest-parse", 1).unwrap();
    assert_eq!(v1.meta.version, 1);
    assert_eq!(v1.meta.parent, None);
}

/// 验证 rollback 不删除版本（仅修改 active 指针）
#[tokio::test]
async fn test_rollback_does_not_delete_versions() {
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();
    set_verified_candidate(&mut registry, "quest-parse", 2)
        .await
        .unwrap();
    registry.promote_candidate("quest-parse").unwrap();
    // active=2

    registry.rollback("quest-parse").unwrap();
    // active=1，但 v2 仍应存在
    assert!(registry.get("quest-parse", 2).is_some());
    assert_eq!(registry.version_count("quest-parse"), 2);
}

// ============================================================
// P5.2.3: EventBus 集成 + SpecRegistered 事件测试
// ============================================================

#[test]
fn test_new_creates_registry_without_event_bus() {
    // P5.2.3: 验证 new() 不连接 EventBus(向后兼容)
    let registry = SpecRegistry::new();
    assert!(registry.event_bus().is_none());
}

#[test]
fn test_with_event_bus_creates_registry_with_bus() {
    // P5.2.3: 验证 with_event_bus() 连接 EventBus
    let bus = EventBus::new();
    let registry = SpecRegistry::with_event_bus(bus);
    assert!(registry.event_bus().is_some());
}

#[test]
fn test_register_without_event_bus_still_works() {
    // P5.2.3: 向后兼容性验证 — 无 EventBus 时 register 仍正常工作
    let mut registry = SpecRegistry::new();
    let spec = make_spec("quest-parse", 1, None);
    let version = registry.register(spec).expect("无 EventBus 时应正常注册");
    assert_eq!(version, 1);
    assert_eq!(registry.total_specs(), 1);
}

#[test]
fn test_register_with_event_bus_publishes_spec_registered_event() {
    // P5.2.3: 验证 register 在有 EventBus 时发布 SpecRegistered 事件
    //
    // §4.4 红线 3: subscribe 必须在 publish 之前同步调用,
    // 否则事件会被静默丢弃(broadcast 不缓存历史)
    let bus = EventBus::new();
    let mut rx = bus.subscribe(); // 先订阅,确保收到事件
    let mut registry = SpecRegistry::with_event_bus(bus);

    // 注册一个初始版本 spec
    let spec = make_spec("quest-parse", 1, None);
    let version = registry.register(spec).expect("注册应成功");
    assert_eq!(version, 1);

    // 验证 SpecRegistered 事件已发布
    let event = rx
        .try_recv()
        .expect("应有 SpecRegistered 事件")
        .expect("事件不应为 None");

    match event {
        NexusEvent::SpecRegistered {
            spec_name,
            spec_version,
            parent_version,
            source,
            ..
        } => {
            assert_eq!(spec_name, "quest-parse");
            assert_eq!(spec_version, 1);
            assert_eq!(parent_version, None); // 初始版本无 parent
            assert_eq!(source, "spec-registry"); // 默认 source
        }
        other => panic!("期望 SpecRegistered 事件,实际: {:?}", other),
    }
}

#[test]
fn test_register_child_version_event_contains_parent() {
    // P5.2.3: 验证注册子版本时,事件的 parent_version 字段正确填充
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    // 注册 v1(初始版本)
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    // 消费 v1 的事件
    let _v1_event = rx.try_recv().unwrap().unwrap();

    // 注册 v2(parent=1)
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .unwrap();

    // 验证 v2 的事件
    let event = rx.try_recv().unwrap().unwrap();
    match event {
        NexusEvent::SpecRegistered {
            spec_name,
            spec_version,
            parent_version,
            source,
            ..
        } => {
            assert_eq!(spec_name, "quest-parse");
            assert_eq!(spec_version, 2);
            assert_eq!(parent_version, Some(1)); // 子版本的 parent 应为 1
            assert_eq!(source, "spec-registry");
        }
        other => panic!("期望 SpecRegistered 事件,实际: {:?}", other),
    }
}

#[test]
fn test_register_with_source_channel_b() {
    // P5.2.3: 验证 register_with_source 可指定 source="rhi-cg-channel-b"
    //
    // 这是通道 B 否决通过后的主注册路径
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    let spec = make_spec("quest-parse", 1, None);
    registry
        .register_with_source(spec, "rhi-cg-channel-b")
        .expect("注册应成功");

    let event = rx.try_recv().unwrap().unwrap();
    match event {
        NexusEvent::SpecRegistered { source, .. } => {
            assert_eq!(source, "rhi-cg-channel-b");
        }
        other => panic!("期望 SpecRegistered 事件,实际: {:?}", other),
    }
}

#[test]
fn test_register_validation_failure_does_not_publish_event() {
    // P5.2.3: 验证 validate() 失败时不发布事件(避免虚假成功通知)
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    // version=0 违反 validate() 的 InvalidVersion 规则
    let mut bad_spec = make_spec("quest-parse", 0, None);
    bad_spec.meta.version = 0;

    let result = registry.register(bad_spec);
    assert!(result.is_err());

    // 验证没有事件被发布
    let event = rx.try_recv().expect("try_recv 不应报错");
    assert!(
        event.is_none(),
        "validate 失败时不应发布 SpecRegistered 事件"
    );
}

#[test]
fn test_register_version_conflict_does_not_publish_event() {
    // P5.2.3: 验证 VersionConflict 失败时不发布事件
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    // 第一次注册成功(发布事件)
    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();
    let _first_event = rx.try_recv().unwrap().unwrap();

    // 第二次重复注册(版本冲突)
    let result = registry.register(make_spec("quest-parse", 1, None));
    assert!(matches!(
        result,
        Err(SpecRegistryError::VersionConflict { .. })
    ));

    // 验证没有新事件被发布
    let event = rx.try_recv().expect("try_recv 不应报错");
    assert!(
        event.is_none(),
        "VersionConflict 失败时不应发布 SpecRegistered 事件"
    );
}

#[test]
fn test_register_immutable_overwrite_does_not_publish_event() {
    // P5.2.3: 验证 ImmutableSpecOverwrite 失败时不发布事件
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    // 注册不可进化 v1(成功,发布事件)
    registry
        .register(make_immutable_spec("critical-rule", 1))
        .unwrap();
    let _first_event = rx.try_recv().unwrap().unwrap();

    // 尝试注册 v2(被不可进化面守护拒绝)
    let result = registry.register(make_spec("critical-rule", 2, Some(1)));
    assert!(matches!(
        result,
        Err(SpecRegistryError::ImmutableSpecOverwrite { .. })
    ));

    // 验证没有新事件被发布
    let event = rx.try_recv().expect("try_recv 不应报错");
    assert!(
        event.is_none(),
        "ImmutableSpecOverwrite 失败时不应发布 SpecRegistered 事件"
    );
}

#[test]
fn test_register_parent_missing_does_not_publish_event() {
    // P5.2.3: 验证 ParentMissing 失败时不发布事件
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    // parent=5 但 v5 未注册
    let result = registry.register(make_spec("quest-parse", 6, Some(5)));
    assert!(matches!(
        result,
        Err(SpecRegistryError::ParentMissing { .. })
    ));

    // 验证没有事件被发布
    let event = rx.try_recv().expect("try_recv 不应报错");
    assert!(
        event.is_none(),
        "ParentMissing 失败时不应发布 SpecRegistered 事件"
    );
}

#[test]
fn test_multiple_registrations_publish_multiple_events() {
    // P5.2.3: 验证多次注册会发布多个事件(无事件合并/丢失)
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    // 注册 3 个不同 spec
    registry.register(make_spec("spec-a", 1, None)).unwrap();
    registry.register(make_spec("spec-b", 1, None)).unwrap();
    registry.register(make_spec("spec-c", 1, None)).unwrap();

    // 应收到 3 个 SpecRegistered 事件
    for expected_name in ["spec-a", "spec-b", "spec-c"] {
        let event = rx.try_recv().unwrap().unwrap();
        match event {
            NexusEvent::SpecRegistered { spec_name, .. } => {
                assert_eq!(spec_name, expected_name);
            }
            other => panic!("期望 SpecRegistered,实际: {:?}", other),
        }
    }

    // 验证无更多事件
    assert!(rx.try_recv().unwrap().is_none());
}

#[test]
fn test_event_metadata_source_is_gsoe_evolution() {
    // P5.2.3: 验证事件 metadata.source 为 "gsoe-evolution"(发布者标识)
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut registry = SpecRegistry::with_event_bus(bus);

    registry
        .register(make_spec("quest-parse", 1, None))
        .unwrap();

    let event = rx.try_recv().unwrap().unwrap();
    match event {
        NexusEvent::SpecRegistered { metadata, .. } => {
            assert_eq!(metadata.source, "gsoe-evolution");
        }
        other => panic!("期望 SpecRegistered,实际: {:?}", other),
    }
}

// ============================================================
// P5.2.3: into_gsoe_error 不可进化面违反映射测试
// ============================================================

#[test]
fn test_into_gsoe_error_maps_immutable_overwrite() {
    // P5.2.3: ImmutableSpecOverwrite 应映射为 ImmutableSurfaceViolated
    let err = SpecRegistryError::ImmutableSpecOverwrite {
        name: "critical-rule".to_string(),
    };
    let gsoe_err = SpecRegistry::into_gsoe_error(err);
    match gsoe_err {
        GsoeError::ImmutableSurfaceViolated { reason } => {
            assert!(reason.contains("critical-rule"));
            assert!(reason.contains("immutable=true"));
        }
        other => panic!("期望 ImmutableSurfaceViolated,实际: {:?}", other),
    }
}

#[test]
fn test_into_gsoe_error_maps_immutable_surface_violation() {
    // P5.2.3: ValidationFailed(ImmutableSurfaceViolation) 应映射为 ImmutableSurfaceViolated
    // 使用 nexus_contracts::ImmutableSurface 的第一个变体做测试
    let surface = ImmutableSurface::RedlineLockAcrossAwait;
    let err = SpecRegistryError::ValidationFailed(HarnessSpecError::ImmutableSurfaceViolation {
        location: "contracts[0].from".to_string(),
        surface,
    });
    let gsoe_err = SpecRegistry::into_gsoe_error(err);
    match gsoe_err {
        GsoeError::ImmutableSurfaceViolated { reason } => {
            assert!(reason.contains("contracts[0].from"));
            assert!(reason.contains("不可进化面"));
        }
        other => panic!("期望 ImmutableSurfaceViolated,实际: {:?}", other),
    }
}

#[test]
fn test_into_gsoe_error_preserves_other_errors_as_config() {
    // P5.2.3: 非不可进化面错误仍归类为 ConfigError(向后兼容)
    let err = SpecRegistryError::NoCandidate {
        name: "test".to_string(),
    };
    let gsoe_err = SpecRegistry::into_gsoe_error(err);
    match gsoe_err {
        GsoeError::ConfigError { reason } => {
            assert!(reason.contains("test"));
            assert!(reason.contains("候选"));
        }
        other => panic!("期望 ConfigError,实际: {:?}", other),
    }

    // 验证 VersionConflict 也归类为 ConfigError
    let err = SpecRegistryError::VersionConflict {
        name: "spec-x".to_string(),
        version: 5,
    };
    let gsoe_err = SpecRegistry::into_gsoe_error(err);
    assert!(matches!(gsoe_err, GsoeError::ConfigError { .. }));
}

#[test]
fn test_into_gsoe_error_maps_immutable_meta_not_marked() {
    // P5.2.3: ValidationFailed(ImmutableMetaNotMarked) 应映射为 ImmutableSurfaceViolated
    let err = SpecRegistryError::ValidationFailed(HarnessSpecError::ImmutableMetaNotMarked {
        name: "critical-redline".to_string(),
    });
    let gsoe_err = SpecRegistry::into_gsoe_error(err);
    match gsoe_err {
        GsoeError::ImmutableSurfaceViolated { reason } => {
            assert!(reason.contains("critical-redline"));
            assert!(reason.contains("immutable=true"));
        }
        other => panic!("期望 ImmutableSurfaceViolated,实际: {:?}", other),
    }
}

// ============================================================
// P5.2.3: Default trait 测试(向后兼容)
// ============================================================

#[test]
fn test_default_creates_registry_without_event_bus() {
    // P5.2.3: Default 实现应保持 new() 语义(无 EventBus)
    let registry = SpecRegistry::default();
    assert!(registry.event_bus().is_none());
    assert_eq!(registry.total_specs(), 0);
}
