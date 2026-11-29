//! A9 工具资源访问契约：平台路径规范化与保守冲突判定。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use nexus_contracts::spec::tool_access::{conflicts, AccessSet, ResourceRef};
use proptest::prelude::*;

fn access(resources: impl IntoIterator<Item = ResourceRef>) -> AccessSet {
    resources.into_iter().collect()
}

#[cfg(windows)]
#[test]
fn windows_paths_normalize_case_separators_dot_segments_and_drive() {
    let left = access([ResourceRef::path(r"C:\Work\Repo\.\src\..\lib.rs")]);
    let right = access([ResourceRef::path("c:/work/repo/LIB.RS")]);

    assert_eq!(left, right);
    assert!(conflicts(&left, &right));
}

#[cfg(windows)]
#[test]
fn path_conflicts_require_a_component_prefix() {
    let parent = access([ResourceRef::path(r"D:\work\repo")]);
    let child = access([ResourceRef::path("d:/WORK/repo/src/main.rs")]);
    let sibling = access([ResourceRef::path(r"d:\work\repository\main.rs")]);

    assert!(conflicts(&parent, &child));
    assert!(!conflicts(&parent, &sibling));
}

#[cfg(windows)]
#[test]
fn unc_paths_are_normalized_as_windows_paths() {
    let share = access([ResourceRef::path(r"\\Server\Share\Dir")]);
    let same_share = access([ResourceRef::path("//server/share/dir")]);
    let child = access([ResourceRef::path("//server/share/dir/file.txt")]);

    assert_eq!(share, same_share);
    assert!(conflicts(&share, &child));
}

#[test]
fn invalid_paths_become_unknown_and_conflict_conservatively() {
    let invalid = access([ResourceRef::path("C:\\bad\0path")]);
    let endpoint = access([ResourceRef::endpoint("https://example.test/v1")]);

    assert!(invalid.has_unknown());
    assert!(conflicts(&invalid, &endpoint));
    assert!(conflicts(&endpoint, &invalid));
    assert!(conflicts(&invalid, &AccessSet::default()));
}

#[test]
fn typed_resources_conflict_only_on_identity_or_exclusive_unknown() {
    let endpoint = access([ResourceRef::endpoint("https://example.test/v1")]);
    let same_endpoint = access([ResourceRef::endpoint("https://example.test/v1")]);
    let other_endpoint = access([ResourceRef::endpoint("https://example.test/v2")]);
    let env = access([ResourceRef::env("API_KEY")]);
    let process = access([ResourceRef::process("1234")]);
    let exclusive = access([ResourceRef::Exclusive]);

    assert!(conflicts(&endpoint, &same_endpoint));
    assert!(!conflicts(&endpoint, &other_endpoint));
    assert!(!conflicts(&endpoint, &env));
    assert!(!conflicts(&env, &process));
    assert!(conflicts(&exclusive, &env));
    assert!(conflicts(&env, &exclusive));
    assert!(conflicts(&exclusive, &AccessSet::default()));
}

#[cfg(windows)]
#[test]
fn access_set_is_deduplicated_and_unknown_is_sticky() {
    let mut set = AccessSet::default();
    set.insert(ResourceRef::path("C:\\Repo\\a"));
    set.insert(ResourceRef::path("c:/repo/A"));
    set.insert(ResourceRef::Unknown);

    assert_eq!(set.len(), 2);
    assert!(set.has_unknown());
    assert_eq!(
        set.iter()
            .filter(|resource| matches!(resource, ResourceRef::Unknown))
            .count(),
        1
    );
}

proptest! {
    #[test]
    fn conflicts_are_symmetric(
        left in resource_strategy(),
        right in resource_strategy(),
    ) {
        let left = access([left]);
        let right = access([right]);
        prop_assert_eq!(conflicts(&left, &right), conflicts(&right, &left));
    }

    #[test]
    fn conflicts_are_reflexive(resource in resource_strategy()) {
        let set = access([resource]);
        prop_assert!(conflicts(&set, &set));
    }

    #[test]
    fn adding_resources_cannot_remove_conflicts(
        left in access_strategy(),
        right in access_strategy(),
        extra in resource_strategy(),
    ) {
        let before = conflicts(&left, &right);
        let left = left.with_inserted(extra.clone());
        let right = right.with_inserted(extra);
        prop_assert!(!before || conflicts(&left, &right));
    }

    #[test]
    fn unknown_conflicts_with_every_resource(resource in resource_strategy()) {
        let unknown = access([ResourceRef::Unknown]);
        let resource = access([resource]);
        prop_assert!(conflicts(&unknown, &resource));
        prop_assert!(conflicts(&resource, &unknown));
    }
}

fn resource_strategy() -> impl Strategy<Value = ResourceRef> {
    prop_oneof![
        "[A-Za-z]:[\\\\/][A-Za-z0-9_.\\\\/:-]{0,40}".prop_map(ResourceRef::path),
        "https://[A-Za-z0-9.-]+/[A-Za-z0-9_./-]{0,30}".prop_map(ResourceRef::endpoint),
        "[A-Z][A-Z0-9_]{0,20}".prop_map(ResourceRef::env),
        "[0-9]{1,10}".prop_map(ResourceRef::process),
        Just(ResourceRef::Exclusive),
        "[A-Za-z0-9_./\\:-]{0,40}".prop_map(|_| ResourceRef::Unknown),
    ]
}

fn access_strategy() -> impl Strategy<Value = AccessSet> {
    proptest::collection::vec(resource_strategy(), 0..5)
        .prop_map(|resources| resources.into_iter().collect())
}

#[cfg(windows)]
#[test]
fn read_sets_share_resources_but_any_write_conflicts() {
    let readers_a = AccessSet::default().with_read(ResourceRef::path(r"C:\Repo\src\lib.rs"));
    let readers_b = AccessSet::default().with_read(ResourceRef::path("c:/repo/src/lib.rs"));
    let writer = AccessSet::default().with_write(ResourceRef::path(r"C:\Repo\src\lib.rs"));
    let writer_parent = AccessSet::default().with_write(ResourceRef::path(r"C:\Repo\src"));

    assert_eq!(readers_a, readers_b);
    assert!(!conflicts(&readers_a, &readers_b));
    assert!(conflicts(&readers_a, &writer));
    assert!(conflicts(&writer, &readers_a));
    assert!(conflicts(&writer, &writer_parent));
    assert!(conflicts(&writer_parent, &writer));
}

#[cfg(unix)]
#[test]
fn unix_paths_normalize_dot_segments_and_preserve_case() {
    let left = access([ResourceRef::path("/Work/Repo/./src/../lib.rs")]);
    let same = access([ResourceRef::path("/Work/Repo/lib.rs")]);
    let case_distinct = access([ResourceRef::path("/work/repo/lib.rs")]);
    assert_eq!(left, same);
    assert!(conflicts(&left, &same));
    assert!(!conflicts(&left, &case_distinct));
    assert!(access([ResourceRef::path(r"C:\Repo\src")]).has_unknown());
}

#[cfg(unix)]
#[test]
fn unix_path_conflicts_require_a_component_prefix() {
    let parent = access([ResourceRef::path("/work/repo")]);
    let child = access([ResourceRef::path("/work/repo/src/main.rs")]);
    let sibling = access([ResourceRef::path("/work/repository/main.rs")]);
    assert!(conflicts(&parent, &child));
    assert!(!conflicts(&parent, &sibling));
    assert!(conflicts(
        &access([ResourceRef::path("/")]),
        &access([ResourceRef::path("/work/repo")]),
    ));
}

#[test]
fn read_only_access_set_is_not_reflexive_but_write_remains_reflexive() {
    let read = AccessSet::default().with_read(ResourceRef::endpoint("https://example.test/v1"));
    let write = AccessSet::default().with_write(ResourceRef::endpoint("https://example.test/v1"));

    assert_eq!(read.reads().count(), 1);
    assert_eq!(read.writes().count(), 0);
    assert!(!conflicts(&read, &read));
    assert!(conflicts(&write, &write));
}

#[test]
fn read_and_write_constructors_preserve_access_kind() {
    let read = AccessSet::read(ResourceRef::path("repo/src"));
    let write = AccessSet::write(ResourceRef::path("repo/src"));
    assert_eq!(read.reads().count(), 1);
    assert_eq!(read.writes().count(), 0);
    assert_eq!(write.reads().count(), 0);
    assert_eq!(write.writes().count(), 1);
    assert!(!conflicts(&read, &read));
    assert!(conflicts(&read, &write));
}
