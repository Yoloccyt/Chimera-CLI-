//! A12 descriptor resource/rate contract.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gqep_executor::tool_plane::{ToolClass, ToolDescriptor};
use nexus_contracts::spec::tool_access::{AccessSet, ResourceRef};
use nexus_contracts::tool_plan::SideEffectDecl;

#[test]
fn descriptor_carries_tool_class_resources_and_provider_rate() {
    let descriptor = ToolDescriptor {
        name: "fs.read".into(),
        provider: "fs".into(),
        description: "read a file".into(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 1000,
        max_concurrency: 4,
        max_rps: 20,
        max_burst: 5,
        tool_class: ToolClass::Io,
        access: AccessSet::default().with_read(ResourceRef::path("repo/src")),
        input_schema: None,
    };
    assert_eq!(descriptor.tool_class, ToolClass::Io);
    assert_eq!(descriptor.access.reads().count(), 1);
    assert_eq!(descriptor.max_rps, 20);
    assert_eq!(descriptor.max_burst, 5);
}
#[test]
fn missing_descriptor_access_defaults_to_unknown_not_empty() {
    let json = serde_json::json!({
        "name": "fs.read",
        "provider": "fs",
        "description": "read a file",
        "side_effect": "read_only",
        "timeout_ms": 1000,
        "max_concurrency": 4,
        "input_schema": null
    })
    .to_string();
    let descriptor: ToolDescriptor = serde_json::from_str(&json).unwrap();
    assert!(
        descriptor.access.has_unknown(),
        "missing access must fail closed"
    );
}
