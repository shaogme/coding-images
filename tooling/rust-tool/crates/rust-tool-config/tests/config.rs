use std::str::FromStr;

use rust_tool_config::{Config, ConfigError, ResolutionStrategy, ToolKind, ToolchainTrack};
use rust_tool_model::{HostTriple, Libc, ProfileId, ToolId};

const VALID_CONFIG: &str = r#"
schema-version = 2
binstall-metadata-version = "1.30.0"
supported-hosts = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[toolchains.stable]
track = "stable"
components = ["clippy", "rust-src", "rustfmt"]

[toolchains.nightly]
track = "nightly"
components = ["clippy", "miri", "rust-src", "rustfmt"]

[profiles.rust-common]
toolchains = ["stable", "nightly"]
rust-targets = []

[profiles.rust-wasm]
toolchains = ["stable", "nightly"]
rust-targets = ["wasm32-unknown-unknown"]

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

[tools."cargo-demo"]
kind = "cargo-prebuilt"
crate = "cargo-demo"
version = "1.2.3"
commands = ["cargo-demo"]
profiles = ["rust-wasm"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
strategies = ["crate-metadata", "quick-install"]

[tools."cargo-demo".version-probe]
argv = ["cargo-demo", "--version"]
parser = "semver-token"
"#;

#[test]
fn valid_config_expands_profile_targets_only_where_declared() {
    let config = Config::from_toml(VALID_CONFIG).expect("valid config parses");
    let host = HostTriple::from_str("x86_64-unknown-linux-gnu").expect("host triple parses");
    let common_id = ProfileId::new("rust-common").expect("profile id parses");
    let wasm_id = ProfileId::new("rust-wasm").expect("profile id parses");
    let common = config
        .profile_plan(&common_id, &host)
        .expect("common profile expands");
    let wasm = config
        .profile_plan(&wasm_id, &host)
        .expect("wasm profile expands");

    assert!(common.rust_targets.is_empty());
    assert_eq!(wasm.rust_targets.len(), 1);
    assert_eq!(wasm.rust_targets[0].to_string(), "wasm32-unknown-unknown");
    assert_eq!(common.tools.len(), 1);
    assert_eq!(common.tools[0].as_str(), "rustup");
    assert_eq!(wasm.tools.len(), 1);
    assert_eq!(wasm.tools[0].as_str(), "cargo-demo");
    assert_eq!(
        config.toolchains()[&common.toolchains[0]].track(),
        ToolchainTrack::Stable
    );
    assert_eq!(
        config.tools()[&wasm.tools[0]].kind(),
        ToolKind::CargoPrebuilt
    );
    assert_eq!(
        config.tools()[&wasm.tools[0]].strategies(),
        Some(
            &[
                ResolutionStrategy::CrateMetadata,
                ResolutionStrategy::QuickInstall
            ][..]
        )
    );
}

#[test]
fn migration_fixture_covers_existing_tool_commands_and_platform_overrides() {
    let config = Config::from_toml(include_str!("../../../fixtures/rust-tools.toml"))
        .expect("migration fixture parses");
    let cargo_edit = ToolId::new("cargo-edit").expect("tool ID parses");
    let wasm_bindgen = ToolId::new("wasm-bindgen-cli").expect("tool ID parses");
    let sccache = ToolId::new("sccache").expect("tool ID parses");
    let cargo_deny = ToolId::new("cargo-deny").expect("tool ID parses");
    let wasmi = ToolId::new("wasmi_cli").expect("tool ID parses");
    let cargo_bloat = ToolId::new("cargo-bloat").expect("tool ID parses");

    assert_eq!(config.tools().len(), 19);
    assert_eq!(config.tools()[&cargo_edit].commands().len(), 3);
    assert_eq!(config.tools()[&wasm_bindgen].commands().len(), 2);
    assert_eq!(config.tools()[&sccache].artifact_libc(), Some(Libc::Musl));
    assert_eq!(
        config.tools()[&cargo_deny].artifact_libc(),
        Some(Libc::Musl)
    );
    let cargo_bloat_probe = config.tools()[&cargo_bloat].version_probe().argv();
    assert_eq!(cargo_bloat_probe[0], "cargo");
    assert_eq!(cargo_bloat_probe[1], "bloat");
    assert_eq!(cargo_bloat_probe[2], "--version");
    assert_eq!(
        config.tools()[&wasmi]
            .binstall()
            .and_then(|value| value.pkg_fmt()),
        Some("txz")
    );
}

#[test]
fn canonical_toml_ignores_comments_and_table_key_order() {
    let reordered = r#"
# a comment does not affect the normalized representation
supported-hosts = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
schema-version = 2
binstall-metadata-version = "1.30.0"

[tools."cargo-demo".version-probe]
parser = "semver-token"
argv = ["cargo-demo", "--version"]

[profiles.rust-wasm]
rust-targets = ["wasm32-unknown-unknown"]
toolchains = ["stable", "nightly"]

[tools."cargo-demo"]
strategies = ["crate-metadata", "quick-install"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
profiles = ["rust-wasm"]
commands = ["cargo-demo"]
version = "1.2.3"
crate = "cargo-demo"
kind = "cargo-prebuilt"

[tools.rustup.version-probe]
parser = "semver-token"
argv = ["rustup", "--version"]

[tools.rustup]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
profiles = ["rust-common"]
commands = ["rustup"]
version = "latest-stable"
repository = "rust-lang/rustup"
kind = "rustup-dist"

[profiles.rust-common]
rust-targets = []
toolchains = ["stable", "nightly"]

[toolchains.nightly]
components = ["clippy", "miri", "rust-src", "rustfmt"]
track = "nightly"

[toolchains.stable]
components = ["clippy", "rust-src", "rustfmt"]
track = "stable"
"#;
    let original = Config::from_toml(VALID_CONFIG).expect("valid config parses");
    let reordered = Config::from_toml(reordered).expect("reordered config parses");

    assert_eq!(original.canonical_toml(), reordered.canonical_toml());
}

#[test]
fn strict_schema_rejects_unknown_fields_and_providers() {
    let unknown_field = VALID_CONFIG.replace(
        "schema-version = 2",
        "schema-version = 2\nunknown-root = true",
    );
    let unknown_provider =
        VALID_CONFIG.replace("kind = \"cargo-prebuilt\"", "kind = \"source-build\"");
    let unknown_tool_field = VALID_CONFIG.replace(
        "kind = \"cargo-prebuilt\"",
        "kind = \"cargo-prebuilt\"\nunknown-tool-option = true",
    );
    let unknown_strategy = VALID_CONFIG.replace(
        "strategies = [\"crate-metadata\", \"quick-install\"]",
        "strategies = [\"compile\"]",
    );

    assert!(Config::from_toml(&unknown_field).is_err());
    assert!(Config::from_toml(&unknown_provider).is_err());
    assert!(Config::from_toml(&unknown_tool_field).is_err());
    assert!(Config::from_toml(&unknown_strategy).is_err());
}

#[test]
fn references_duplicates_and_invalid_targets_are_rejected() {
    let missing_toolchain = VALID_CONFIG.replace(
        "toolchains = [\"stable\", \"nightly\"]",
        "toolchains = [\"missing\"]",
    );
    let duplicate_command =
        VALID_CONFIG.replace("commands = [\"cargo-demo\"]", "commands = [\"rustup\"]");
    let duplicate_profile = VALID_CONFIG.replace(
        "profiles = [\"rust-wasm\"]",
        "profiles = [\"rust-wasm\", \"rust-wasm\"]",
    );
    let invalid_target = VALID_CONFIG.replace("wasm32-unknown-unknown", "not-a-target-triple");

    assert!(Config::from_toml(&missing_toolchain).is_err());
    assert!(Config::from_toml(&duplicate_command).is_err());
    assert!(Config::from_toml(&duplicate_profile).is_err());
    assert!(Config::from_toml(&invalid_target).is_err());

    let missing_crate = VALID_CONFIG.replace("crate = \"cargo-demo\"\n", "");
    let unknown_version = VALID_CONFIG.replace("version = \"1.2.3\"", "version = \"latest\"");
    assert!(Config::from_toml(&missing_crate).is_err());
    assert!(Config::from_toml(&unknown_version).is_err());
}

#[test]
fn source_builds_and_incomplete_or_bad_version_probes_are_rejected() {
    let source_build = VALID_CONFIG.replace(
        "kind = \"cargo-prebuilt\"",
        "kind = \"cargo-prebuilt\"\nallow-source-build = true",
    );
    let missing_probe = VALID_CONFIG.replace(
        "[tools.\"cargo-demo\".version-probe]\nargv = [\"cargo-demo\", \"--version\"]\nparser = \"semver-token\"",
        "",
    );
    let bad_probe = VALID_CONFIG.replace(
        "argv = [\"cargo-demo\", \"--version\"]",
        "argv = [\"unknown-command\", \"--version\"]",
    );
    let empty_probe = VALID_CONFIG.replace("argv = [\"cargo-demo\", \"--version\"]", "argv = []");

    assert!(Config::from_toml(&source_build).is_err());
    assert!(Config::from_toml(&missing_probe).is_err());
    assert!(Config::from_toml(&bad_probe).is_err());
    assert!(Config::from_toml(&empty_probe).is_err());
}

#[test]
fn binstall_templates_are_checked_for_formats_paths_and_variables() {
    let valid_override = VALID_CONFIG.replace(
        "[tools.\"cargo-demo\".version-probe]",
        "[tools.\"cargo-demo\".binstall]\npkg-url = \"https://example.invalid/v{version}/{target}.txz\"\npkg-fmt = \"txz\"\nbin-dir = \"package-{version}/{bin}\"\n\n[tools.\"cargo-demo\".version-probe]",
    );
    let unknown_variable = valid_override.replace("{target}", "{unknown-target}");
    let unsafe_path = valid_override.replace("package-{version}/{bin}", "../{bin}");
    let bad_format = valid_override.replace("pkg-fmt = \"txz\"", "pkg-fmt = \"rar\"");
    let insecure_url = valid_override.replace("https://example.invalid", "http://example.invalid");

    assert!(Config::from_toml(&valid_override).is_ok());
    assert!(Config::from_toml(&unknown_variable).is_err());
    assert!(Config::from_toml(&unsafe_path).is_err());
    assert!(Config::from_toml(&bad_format).is_err());
    assert!(Config::from_toml(&insecure_url).is_err());

    let multi_command_binary_url = VALID_CONFIG
        .replace(
            "commands = [\"cargo-demo\"]",
            "commands = [\"cargo-demo\", \"cargo-demo-extra\"]",
        )
        .replace(
            "[tools.\"cargo-demo\".version-probe]",
            "[tools.\"cargo-demo\".binstall]\npkg-url = \"https://example.invalid/{bin}/{target}.tar.gz\"\n\n[tools.\"cargo-demo\".version-probe]",
        );
    assert!(Config::from_toml(&multi_command_binary_url).is_err());
}

#[test]
fn rustup_requires_supported_host_coverage_and_its_fixed_command_mapping() {
    let wrong_command =
        VALID_CONFIG.replace("commands = [\"rustup\"]", "commands = [\"rustup-init\"]");
    let missing_host = VALID_CONFIG.replacen(
        "targets = [\"x86_64-unknown-linux-gnu\", \"aarch64-unknown-linux-gnu\"]",
        "targets = [\"x86_64-unknown-linux-gnu\"]",
        1,
    );
    let unknown_host = HostTriple::from_str("x86_64-apple-darwin").expect("valid host triple");
    let config = Config::from_toml(VALID_CONFIG).expect("valid config parses");
    let profile = ProfileId::new("rust-common").expect("profile ID parses");

    assert!(Config::from_toml(&wrong_command).is_err());
    assert!(Config::from_toml(&missing_host).is_err());
    assert!(config.profile_plan(&profile, &unknown_host).is_err());
}

#[test]
fn rustup_host_targets_cannot_be_replaced_by_artifact_overrides() {
    let source = VALID_CONFIG.replace(
        "targets = [\"x86_64-unknown-linux-gnu\", \"aarch64-unknown-linux-gnu\"]\n\n[tools.rustup.version-probe]",
        "targets = [\"x86_64-unknown-linux-musl\", \"aarch64-unknown-linux-musl\"]\nartifact-libc = \"musl\"\n\n[tools.rustup.version-probe]",
    );

    let error = Config::from_toml(&source).expect_err("rustup host artifacts are exact");
    assert!(matches!(error, ConfigError::Invalid { .. }));
}

#[test]
fn schema_v2_host_scope_and_miri_track_requirements_are_enforced() {
    let non_linux_host = VALID_CONFIG.replace("x86_64-unknown-linux-gnu", "x86_64-apple-darwin");
    let stable_miri = VALID_CONFIG.replace(
        "[toolchains.stable]\ntrack = \"stable\"\ncomponents = [\"clippy\", \"rust-src\", \"rustfmt\"]",
        "[toolchains.stable]\ntrack = \"stable\"\ncomponents = [\"miri\"]",
    );

    assert!(Config::from_toml(&non_linux_host).is_err());
    assert!(Config::from_toml(&stable_miri).is_err());
}

#[test]
fn schema_v2_requires_a_stable_binstall_metadata_version() {
    let old_schema = VALID_CONFIG.replace("schema-version = 2", "schema-version = 1");
    let missing_version = VALID_CONFIG.replace("binstall-metadata-version = \"1.30.0\"\n", "");
    let prerelease_version = VALID_CONFIG.replace(
        "binstall-metadata-version = \"1.30.0\"",
        "binstall-metadata-version = \"1.30.0-rc.1\"",
    );
    let build_version = VALID_CONFIG.replace(
        "binstall-metadata-version = \"1.30.0\"",
        "binstall-metadata-version = \"1.30.0+build.1\"",
    );

    assert!(Config::from_toml(&old_schema).is_err());
    assert!(Config::from_toml(&missing_version).is_err());
    assert!(Config::from_toml(&prerelease_version).is_err());
    assert!(Config::from_toml(&build_version).is_err());
    assert_eq!(
        Config::from_toml(VALID_CONFIG)
            .expect("valid config parses")
            .binstall_metadata_version()
            .to_string(),
        "1.30.0"
    );
}
