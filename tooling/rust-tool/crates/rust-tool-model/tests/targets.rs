use std::str::FromStr;

use rust_tool_model::{
    Architecture, ArchivePath, ArtifactTriple, CommandId, CommandRegistry, HostTriple, Libc,
    OperatingSystem, Sha256Digest, TargetTriple, ToolId,
};
use serde_json::{from_str, to_string};

#[test]
fn target_triple_components_and_canonical_round_trip_are_preserved() {
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid GNU host");
    let target = host.target();

    assert_eq!(target.architecture(), Architecture::X86_64);
    assert_eq!(target.operating_system(), OperatingSystem::Linux);
    assert_eq!(target.libc(), Some(Libc::Gnu));
    assert_eq!(host.to_string(), "x86_64-unknown-linux-gnu");

    let parsed = TargetTriple::from_str(&host.to_string()).expect("canonical triple parses");
    assert_eq!(parsed, *target);
}

#[test]
fn host_and_artifact_triples_keep_libc_selection_explicit() {
    let host = HostTriple::from_str("aarch64-unknown-linux-gnu").expect("valid GNU host");
    let default_artifact = host.artifact_triple(None).expect("host artifact is valid");
    let musl_artifact = host
        .artifact_triple(Some(Libc::Musl))
        .expect("musl artifact is valid");

    assert_eq!(default_artifact.to_string(), "aarch64-unknown-linux-gnu");
    assert_eq!(musl_artifact.to_string(), "aarch64-unknown-linux-musl");
    assert_ne!(default_artifact, musl_artifact);
    assert_eq!(
        ArtifactTriple::from_str(&musl_artifact.to_string()),
        Ok(musl_artifact)
    );
}

#[test]
fn known_rust_targets_with_unknown_os_components_remain_valid() {
    let target = TargetTriple::from_str("wasm32-unknown-unknown").expect("valid wasm target");

    assert_eq!(target.to_string(), "wasm32-unknown-unknown");
    assert_eq!(TargetTriple::from_str(&target.to_string()), Ok(target));
}

#[test]
fn target_triple_and_validated_values_reject_malformed_input() {
    assert!(TargetTriple::from_str("").is_err());
    assert!(ToolId::new("Uppercase").is_err());
    assert!(CommandId::new("../rustup").is_err());
    assert!(Sha256Digest::new("A".repeat(64)).is_err());
    assert!(ArchivePath::new("bin/../rustup").is_err());
    assert!(ArchivePath::new("/usr/bin/rustup").is_err());
    assert!(ArchivePath::new("C:/usr/bin/rustup").is_err());
    assert!(ArchivePath::new("bin/rus\0tup").is_err());
}

#[test]
fn libc_overrides_fail_for_non_linux_hosts() {
    let host = HostTriple::from_str("aarch64-apple-darwin").expect("valid Apple host");

    assert!(host.artifact_triple(Some(Libc::Musl)).is_err());
}

#[test]
fn tool_and_command_ids_use_separate_namespaces_but_command_owners_are_unique() {
    let tool = ToolId::new("rustup").expect("valid tool id");
    let same_named_command = CommandId::new("rustup").expect("valid command id");
    let other_tool = ToolId::new("cargo-binstall").expect("valid second tool id");
    let mut registry = CommandRegistry::default();

    assert_eq!(tool.as_str(), same_named_command.as_str());
    registry
        .claim(same_named_command.clone(), tool.clone())
        .expect("first owner claim succeeds");

    let conflict = registry
        .claim(same_named_command.clone(), other_tool.clone())
        .expect_err("a command cannot have two owners");
    assert_eq!(conflict.command(), &same_named_command);
    assert_eq!(conflict.existing_owner(), &tool);
    assert_eq!(conflict.requested_owner(), &other_tool);
    assert_eq!(registry.owner(&same_named_command), Some(&tool));
    assert_eq!(registry.len(), 1);
}

#[test]
fn serialized_triples_and_ids_are_validated_on_read() {
    let triple = TargetTriple::from_str("x86_64-unknown-linux-musl").expect("valid triple");
    let id = ToolId::new("cargo-binstall").expect("valid tool id");
    let serialized_triple = to_string(&triple).expect("triple serializes");
    let serialized_id = to_string(&id).expect("id serializes");
    let decoded_triple = from_str::<TargetTriple>(&serialized_triple).expect("triple deserializes");
    let decoded_id = from_str::<ToolId>(&serialized_id).expect("id deserializes");

    assert_eq!(serialized_triple, "\"x86_64-unknown-linux-musl\"");
    assert_eq!(decoded_triple, triple);
    assert_eq!(decoded_id, id);
    assert!(from_str::<ToolId>("\"Invalid_ID\"").is_err());
    assert!(from_str::<TargetTriple>("\"not-a-target\"").is_err());
}
