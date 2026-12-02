use std::{io::Cursor, str::FromStr};

use rust_tool_model::{HostTriple, TargetTriple, ToolchainComponent};
use rust_tool_rust_dist::{
    LockedDistArtifact, RustDistArchiveFormat, RustDistError, RustDistManifest,
};
use toml::{Value, from_str, to_string};

const STABLE_MANIFEST: &str = include_str!("../../../fixtures/rust-dist-stable.toml");
const NIGHTLY_MANIFEST: &str = include_str!("../../../fixtures/rust-dist-nightly.toml");

#[test]
fn stable_manifest_resolves_host_extensions_and_wasm_target_separately() {
    let manifest = RustDistManifest::from_toml(STABLE_MANIFEST).expect("parse stable fixture");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let wasm = TargetTriple::from_str("wasm32-unknown-unknown").expect("valid target");
    let plan = manifest
        .resolve_for(
            &host,
            &[
                ToolchainComponent::Clippy,
                ToolchainComponent::RustSrc,
                ToolchainComponent::Rustfmt,
            ],
            &[wasm],
        )
        .expect("resolve stable components");

    assert_eq!(plan.manifest_date(), "2026-11-30");
    assert_eq!(plan.compiler_version(), "1.91.0");
    let package_names = plan
        .host_components()
        .iter()
        .map(|component| component.package())
        .collect::<Vec<_>>();
    assert_eq!(
        package_names,
        [
            "rustc",
            "cargo",
            "rust-std",
            "clippy-preview",
            "rust-src",
            "rustfmt-preview"
        ]
    );
    assert_eq!(plan.host_components()[4].target(), "*");
    assert_eq!(plan.target_components().len(), 1);
    assert_eq!(
        plan.target_components()[0].target().to_string(),
        "wasm32-unknown-unknown"
    );
    assert_eq!(
        plan.target_components()[0].components()[0].package(),
        "rust-std"
    );
    assert!(
        plan.host_components()
            .iter()
            .all(|component| component.target() != "wasm32-unknown-unknown")
    );
}

#[test]
fn host_selection_uses_the_matching_architecture_records() {
    let manifest = RustDistManifest::from_toml(STABLE_MANIFEST).expect("parse stable fixture");
    let host = HostTriple::from_str("aarch64-unknown-linux-gnu").expect("valid host");
    let plan = manifest
        .resolve_for(&host, &[], &[])
        .expect("resolve arm64 host");

    assert_eq!(plan.host().to_string(), "aarch64-unknown-linux-gnu");
    assert_eq!(plan.host_components().len(), 3);
    assert!(
        plan.host_components()
            .iter()
            .all(|component| { component.url().contains("aarch64-unknown-linux-gnu") })
    );
}

#[test]
fn host_component_reference_takes_precedence_over_wildcard_reference() {
    let source = STABLE_MANIFEST.replacen(
        "{ pkg = \"clippy-preview\", target = \"x86_64-unknown-linux-gnu\" },",
        "{ pkg = \"clippy-preview\", target = \"*\" },\n  { pkg = \"clippy-preview\", target = \"x86_64-unknown-linux-gnu\" },",
        1,
    );
    let manifest = RustDistManifest::from_toml(&source).expect("parse manifest");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let plan = manifest
        .resolve_for(&host, &[ToolchainComponent::Clippy], &[])
        .expect("exact host component reference wins");
    let clippy = plan
        .host_components()
        .iter()
        .find(|component| component.package() == "clippy-preview")
        .expect("clippy component exists");

    assert_eq!(clippy.target(), "x86_64-unknown-linux-gnu");
}

#[test]
fn duplicate_exact_component_references_are_rejected() {
    let source = STABLE_MANIFEST.replacen(
        "{ pkg = \"clippy-preview\", target = \"x86_64-unknown-linux-gnu\" },",
        "{ pkg = \"clippy-preview\", target = \"x86_64-unknown-linux-gnu\" },\n  { pkg = \"clippy-preview\", target = \"x86_64-unknown-linux-gnu\" },",
        1,
    );
    let manifest = RustDistManifest::from_toml(&source).expect("parse manifest");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let error = manifest
        .resolve_for(&host, &[ToolchainComponent::Clippy], &[])
        .expect_err("duplicate exact references must be rejected");

    assert!(matches!(
        error,
        RustDistError::AmbiguousComponentReference { .. }
    ));
}

#[test]
fn dated_nightly_manifest_maps_miri_and_normalizes_compiler_version() {
    let manifest = RustDistManifest::from_toml(NIGHTLY_MANIFEST).expect("parse nightly fixture");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let plan = manifest
        .resolve_for(
            &host,
            &[ToolchainComponent::Miri, ToolchainComponent::RustSrc],
            &[],
        )
        .expect("resolve nightly components");

    assert_eq!(plan.manifest_date(), "2026-12-01");
    assert_eq!(plan.compiler_version(), "1.92.0-nightly");
    assert_eq!(plan.host_components()[3].package(), "miri-preview");
    assert_eq!(plan.host_components()[4].package(), "rust-src");
}

#[test]
fn each_component_digest_matches_the_selected_manifest_checksum() {
    let manifest = RustDistManifest::from_toml(STABLE_MANIFEST).expect("parse stable fixture");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let plan = manifest
        .resolve_for(&host, &[], &[])
        .expect("resolve base components");
    let component = &plan.host_components()[0];

    assert_eq!(
        component.sha256().as_str(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert!(component.url().ends_with(".tar.xz"));
    assert_eq!(component.format(), RustDistArchiveFormat::TarXz);
    component
        .verify_reader(Cursor::new(b""))
        .expect("empty fixture body matches its manifest checksum");
    let mismatch = component
        .verify_contents(b"different component archive")
        .expect_err("a different archive body must fail digest verification");
    assert!(matches!(mismatch, RustDistError::ChecksumMismatch { .. }));
}

#[test]
fn zstd_archive_wins_and_effective_manifest_keeps_only_the_locked_candidate() {
    let source = STABLE_MANIFEST.replacen(
        "available = true\nurl = \"https://static.rust-lang.org/dist/rustc-x86_64-unknown-linux-gnu.tar.gz\"",
        "available = true\nzst_url = \"https://static.rust-lang.org/dist/rustc-x86_64-unknown-linux-gnu.tar.zst\"\nzst_hash = \"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\"\nurl = \"https://static.rust-lang.org/dist/rustc-x86_64-unknown-linux-gnu.tar.gz\"",
        1,
    );
    let manifest = RustDistManifest::from_toml(&source).expect("parse manifest");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let plan = manifest
        .resolve_for(&host, &[], &[])
        .expect("resolve host components");
    let rustc = &plan.host_components()[0];
    assert_eq!(rustc.format(), RustDistArchiveFormat::TarZst);
    assert!(rustc.url().ends_with(".tar.zst"));

    let locked = LockedDistArtifact::new(
        rustc.package(),
        rustc.target(),
        rustc.url(),
        rustc.sha256().clone(),
    );
    let effective = manifest
        .effective_toml(&host.to_string(), &[locked])
        .expect("effective manifest serializes");
    let effective_value: Value = from_str(&effective).expect("effective TOML parses");
    let rustc_target = &effective_value["pkg"]["rustc"]["target"][host.to_string()];
    assert_eq!(rustc_target["zst_url"].as_str(), Some(rustc.url()));
    assert!(rustc_target.get("xz_url").is_none());
    assert!(rustc_target.get("url").is_none());
    assert!(effective_value["pkg"]["rust"]["target"][host.to_string()]["components"].is_array());
    let parsed_effective = RustDistManifest::from_toml(&effective).expect("effective parses");
    let mut rustup_serialized = effective_value;
    rustup_serialized["pkg"]["rust"]["target"][host.to_string()]
        .as_table_mut()
        .expect("Rust package target is a table")
        .insert("available".to_owned(), Value::Boolean(false));
    rustup_serialized["pkg"]["rustc"]["target"][host.to_string()]
        .as_table_mut()
        .expect("rustc target is a table")
        .insert("components".to_owned(), Value::Array(Vec::new()));
    rustup_serialized["pkg"]["rustc"]["target"][host.to_string()]
        .as_table_mut()
        .expect("rustc target is a table")
        .insert("extensions".to_owned(), Value::Array(Vec::new()));
    for (relation, is_extension) in [("components", false), ("extensions", true)] {
        let references = rustup_serialized["pkg"]["rust"]["target"][host.to_string()]
            .get_mut(relation)
            .and_then(Value::as_array_mut)
            .expect("Rust package relations are arrays");
        for reference in references {
            reference
                .as_table_mut()
                .expect("Rust package relation is a table")
                .insert("is_extension".to_owned(), Value::Boolean(is_extension));
        }
    }
    rustup_serialized
        .as_table_mut()
        .expect("manifest is a table")
        .insert("unknown-rustup-field".to_owned(), Value::Boolean(true));
    let rustup_text = to_string(&rustup_serialized).expect("normalized manifest serializes");
    let rustup_manifest = RustDistManifest::from_toml(&rustup_text).expect("normalized parses");
    assert!(parsed_effective.semantically_matches(&rustup_manifest));
}

#[test]
fn invalid_locked_distribution_urls_are_rejected_before_manifest_use() {
    let source = STABLE_MANIFEST.replace(
        "https://static.rust-lang.org/dist/rustc-x86_64-unknown-linux-gnu.tar.xz",
        "https://static.rust-lang.org/dist/../escape.tar.xz",
    );
    let manifest = RustDistManifest::from_toml(&source).expect("manifest syntax parses");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");

    assert!(matches!(
        manifest.resolve_for(&host, &[], &[]),
        Err(RustDistError::InsecureUrl { .. })
    ));
}

#[test]
fn missing_official_checksum_fails_closed() {
    let missing_hash = STABLE_MANIFEST.replacen(
        "xz_hash = \"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\"",
        "",
        1,
    );
    let manifest = RustDistManifest::from_toml(&missing_hash).expect("parse fixture without hash");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let error = manifest
        .resolve_for(&host, &[], &[])
        .expect_err("missing official checksum must fail");

    assert!(matches!(error, RustDistError::MissingChecksum { .. }));
}

#[test]
fn absent_target_and_undeclared_component_return_actionable_errors() {
    let manifest = RustDistManifest::from_toml(STABLE_MANIFEST).expect("parse stable fixture");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("valid host");
    let absent_target = TargetTriple::from_str("wasm32-wasip1").expect("valid target");
    let target_error = manifest
        .resolve_for(&host, &[], &[absent_target])
        .expect_err("unknown target must fail");
    assert!(matches!(target_error, RustDistError::MissingTarget { .. }));

    let component_error = manifest
        .resolve_for(&host, &[ToolchainComponent::Miri], &[])
        .expect_err("undeclared component must fail");
    assert!(matches!(
        component_error,
        RustDistError::ComponentNotDeclared { .. }
    ));
}

#[test]
fn malformed_manifest_dates_are_rejected() {
    let invalid_date = STABLE_MANIFEST.replace("2026-11-30", "2026-02-30");
    let error =
        RustDistManifest::from_toml(&invalid_date).expect_err("invalid calendar date must fail");

    assert!(matches!(error, RustDistError::InvalidDate { .. }));
}

#[test]
fn unsupported_manifest_schema_versions_are_rejected() {
    let unsupported_version =
        STABLE_MANIFEST.replace("manifest-version = \"2\"", "manifest-version = \"3\"");
    let error = RustDistManifest::from_toml(&unsupported_version)
        .expect_err("unsupported schema version must fail");

    assert!(matches!(
        error,
        RustDistError::UnsupportedManifestVersion { .. }
    ));
}
