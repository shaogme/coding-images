use std::fs;

use rust_tool_config::Config;
use rust_tool_lock::{Lockfile, ToolLock};
use serde_json::{Value, from_str, json};
use tempfile::tempdir;

const LOCK_FIXTURE: &str = include_str!("../../../fixtures/lock-v4.json");
const LOCK_V3_FIXTURE: &str = include_str!("../../../fixtures/lock-v3.json");

const CONFIG: &str = r#"
schema-version = 2
binstall-metadata-version = "1.30.0"
supported-hosts = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[toolchains.stable]
track = "stable"

[profiles.rust-common]
toolchains = ["stable"]
rust-targets = []

[tools.rustup]
kind = "rustup-dist"
repository = "rust-lang/rustup"
version = "latest-stable"
commands = ["rustup"]
profiles = ["rust-common"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[tools.rustup.version-probe]
argv = ["rustup", "--version"]
parser = "semver-token"
"#;

const CARGO_TOOL_CONFIG: &str = r#"
[tools."cargo-demo"]
kind = "cargo-prebuilt"
crate = "cargo-demo"
version = "1.2.3"
commands = ["cargo-demo"]
profiles = ["rust-common"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
strategies = ["crate-metadata", "quick-install"]

[tools."cargo-demo".version-probe]
argv = ["cargo-demo", "--version"]
parser = "semver-token"
"#;

fn config() -> Config {
    Config::from_toml(CONFIG).expect("test config is valid")
}

#[test]
fn binstall_metadata_version_changes_the_config_digest() {
    let original = config();
    let newer = Config::from_toml(&CONFIG.replace(
        "binstall-metadata-version = \"1.30.0\"",
        "binstall-metadata-version = \"1.31.0\"",
    ))
    .expect("updated metadata version is valid");

    assert_ne!(original.canonical_toml(), newer.canonical_toml());
    assert_ne!(
        Lockfile::digest_for_config(&original),
        Lockfile::digest_for_config(&newer)
    );
}

fn fixture_json() -> String {
    LOCK_FIXTURE.replace(
        "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        &Lockfile::digest_for_config(&config()),
    )
}

fn parsed_fixture() -> Lockfile {
    Lockfile::from_json(&fixture_json()).expect("lock fixture parses")
}

fn cargo_config() -> Config {
    let source = format!("{CONFIG}\n{CARGO_TOOL_CONFIG}");
    Config::from_toml(&source).expect("Cargo test config is valid")
}

fn cargo_lock_value(config: &Config) -> Value {
    let mut value = from_str::<Value>(LOCK_FIXTURE).expect("lock fixture is JSON");
    value["configDigest"] = Value::String(Lockfile::digest_for_config(config));
    value["tools"]["cargo-demo"] = json!({
        "version": "1.2.3",
        "provider": "cargo-prebuilt",
        "crate": "cargo-demo",
        "crateChecksum": "4444444444444444444444444444444444444444444444444444444444444444",
        "artifacts": {
            "aarch64-unknown-linux-gnu": {
                "version": "1.2.3",
                "url": "https://example.invalid/cargo-demo-aarch64.tar.gz",
                "sha256": "5555555555555555555555555555555555555555555555555555555555555555",
                "format": "tar.gz",
                "resolution": "crate-metadata",
                "binaries": { "cargo-demo": "cargo-demo" }
            },
            "x86_64-unknown-linux-gnu": {
                "version": "1.2.3",
                "url": "https://example.invalid/cargo-demo-x86_64.tar.gz",
                "sha256": "6666666666666666666666666666666666666666666666666666666666666666",
                "format": "tar.gz",
                "resolution": "crate-metadata",
                "binaries": { "cargo-demo": "cargo-demo" }
            }
        }
    });
    value
}

fn duplicate_artifact_entry(source: &str) -> String {
    let artifact_map_start = source
        .find("\"artifacts\": {")
        .expect("artifact map exists");
    let artifact_key_start = source[artifact_map_start..]
        .find("\"aarch64-unknown-linux-gnu\": {")
        .map(|offset| artifact_map_start + offset)
        .expect("aarch64 artifact exists");
    let value_start = source[artifact_key_start..]
        .find('{')
        .map(|offset| artifact_key_start + offset)
        .expect("artifact value is an object");
    let mut depth = 0;
    let value_end = source.as_bytes()[value_start..]
        .iter()
        .enumerate()
        .find_map(|(offset, byte)| {
            match byte {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(value_start + offset + 1)
        })
        .expect("artifact object is balanced");
    let artifact_entry = &source[artifact_key_start..value_end];
    source.replacen(
        artifact_entry,
        &format!("{artifact_entry},\n        {artifact_entry}"),
        1,
    )
}

#[test]
fn v4_fixture_round_trips_with_stable_json_serialization() {
    let lock = parsed_fixture();
    let first = lock.to_json().expect("lock serializes");
    let second = Lockfile::from_json(&first)
        .expect("serialized lock parses")
        .to_json()
        .expect("serialized lock remains serializable");

    assert_eq!(first, second);
    assert_eq!(lock.schema_version(), 4);
    assert_eq!(lock.config_digest(), Lockfile::digest_for_config(&config()));
    assert_eq!(lock.host_targets().len(), 2);
    assert!(
        lock.toolchains()
            .contains_key(&"stable".parse().expect("ID parses"))
    );
    assert!(
        lock.tools()
            .contains_key(&"rustup".parse().expect("ID parses"))
    );
}

#[test]
fn v3_locks_are_rejected_without_implicit_migration() {
    let source = LOCK_V3_FIXTURE.replace(
        "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        &Lockfile::digest_for_config(&config()),
    );

    assert!(Lockfile::from_json(&source).is_err());
}

#[test]
fn validation_accepts_matching_config_and_ignores_comments() {
    let lock = parsed_fixture();
    let commented = Config::from_toml(&format!("# comment does not affect the digest\n{CONFIG}"))
        .expect("commented config is valid");

    lock.validate(&config()).expect("lock matches config");
    lock.validate(&commented)
        .expect("semantic config digest ignores comments");
}

#[test]
fn crate_manifest_checksum_is_required_for_every_cargo_resolution_source() {
    let config = cargo_config();
    let metadata_lock =
        Lockfile::from_json(&cargo_lock_value(&config).to_string()).expect("Cargo lock parses");
    metadata_lock
        .validate(&config)
        .expect("crate metadata lock includes its checksum");

    let mut missing_checksum = cargo_lock_value(&config);
    missing_checksum["tools"]["cargo-demo"]
        .as_object_mut()
        .expect("tool lock is an object")
        .remove("crateChecksum");
    let invalid_metadata_lock = Lockfile::from_json(&missing_checksum.to_string())
        .expect("missing checksum is a semantic error");

    let mut quick_install = cargo_lock_value(&config);
    let cargo_tool = quick_install["tools"]["cargo-demo"]
        .as_object_mut()
        .expect("tool lock is an object");
    for artifact in cargo_tool["artifacts"]
        .as_object_mut()
        .expect("artifact map is an object")
        .values_mut()
    {
        artifact["resolution"] = Value::String("quick-install".to_owned());
    }
    let quick_install_lock =
        Lockfile::from_json(&quick_install.to_string()).expect("QuickInstall lock parses");

    assert!(invalid_metadata_lock.validate(&config).is_err());
    quick_install_lock
        .validate(&config)
        .expect("QuickInstall lock includes its crate archive checksum");

    let mut missing_quick_install_checksum = quick_install;
    missing_quick_install_checksum["tools"]["cargo-demo"]
        .as_object_mut()
        .expect("tool lock is an object")
        .remove("crateChecksum");
    let invalid_quick_install_lock =
        Lockfile::from_json(&missing_quick_install_checksum.to_string())
            .expect("missing checksum is a semantic error");

    assert!(invalid_quick_install_lock.validate(&config).is_err());
}

#[test]
fn validation_rejects_stale_digest_and_missing_platform_artifacts() {
    let lock = parsed_fixture();
    let changed_config = Config::from_toml(&CONFIG.replace(
        "argv = [\"rustup\", \"--version\"]",
        "argv = [\"rustup\", \"-V\"]",
    ))
    .expect("changed config remains valid");
    let mut value = from_str::<Value>(&fixture_json()).expect("fixture is JSON");
    value["tools"]["rustup"]["artifacts"]
        .as_object_mut()
        .expect("artifact map is an object")
        .remove("aarch64-unknown-linux-gnu");
    let incomplete = Lockfile::from_json(&value.to_string()).expect("incomplete lock parses");

    assert!(lock.validate(&changed_config).is_err());
    assert!(incomplete.validate(&config()).is_err());
}

#[test]
fn invalid_digest_and_inconsistent_artifact_versions_are_rejected() {
    let invalid_digest = LOCK_FIXTURE.replace(
        "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        "sha256:xyz",
    );
    let mut value = from_str::<Value>(&fixture_json()).expect("fixture is JSON");
    value["tools"]["rustup"]["artifacts"]["x86_64-unknown-linux-gnu"]["version"] =
        Value::String("1.28.0".to_owned());
    let mismatched = Lockfile::from_json(&value.to_string()).expect("version mismatch parses");
    let invalid_artifact_digest = fixture_json().replace(
        "\"sha256\": \"2222222222222222222222222222222222222222222222222222222222222222\"",
        "\"sha256\": \"not-a-sha256\"",
    );

    assert!(Lockfile::from_json(&invalid_digest).is_err());
    assert!(Lockfile::from_json(&invalid_artifact_digest).is_err());
    assert!(mismatched.validate(&config()).is_err());
}

#[test]
fn duplicate_json_map_keys_are_rejected() {
    let duplicate = fixture_json().replace(
        "\"rustup\": \"rustup-init\"",
        "\"rustup\": \"rustup-init\", \"rustup\": \"rustup-init\"",
    );
    let duplicate_artifact = duplicate_artifact_entry(&fixture_json());

    assert!(Lockfile::from_json(&duplicate).is_err());
    assert!(Lockfile::from_json(&duplicate_artifact).is_err());
}

#[test]
fn atomic_write_replaces_complete_lock_and_preserves_blocked_destination() {
    let lock = parsed_fixture();
    let directory = tempdir().expect("temporary directory is available");
    let destination = directory.path().join("rust-tools.lock.json");
    fs::write(&destination, "old lock content").expect("old lock is created");
    lock.write_atomic(&destination)
        .expect("atomic lock write succeeds");
    let written = Lockfile::read(&destination).expect("written lock parses");

    assert_eq!(written, lock);
    written
        .validate(&config())
        .expect("written lock remains valid");

    let blocked = directory.path().join("blocked-lock");
    fs::create_dir(&blocked).expect("blocking directory is created");
    let sentinel = blocked.join("keep.txt");
    fs::write(&sentinel, "existing data").expect("sentinel is written");
    assert!(written.write_atomic(&blocked).is_err());
    assert_eq!(
        fs::read_to_string(sentinel).expect("sentinel remains"),
        "existing data"
    );
}

#[test]
fn tool_lock_api_exposes_platform_artifact_records() {
    let lock = parsed_fixture();
    let rustup = &lock.tools()[&"rustup".parse().expect("ID parses")];
    let _: &ToolLock = rustup;
    assert_eq!(rustup.artifacts.len(), 2);
}
