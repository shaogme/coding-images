use std::str::FromStr;

use flate2::{Compression, write::GzEncoder};
use rust_tool_binstall::{
    BinaryLocator, BinstallError, BinstallOverrideSet, BinstallResolutionContext, BinstallStrategy,
    CrateManifest, GithubRelease, QuickInstall,
};
use rust_tool_model::{
    ArchiveFormat, ArchivePath, ArtifactTriple, ResolutionSource, SemverVersion,
};
use tar::{Builder, Header};

const PACKAGE: &str = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"

[[bin]]
name = "demo-cli"

[package.metadata.binstall]
pkg-url = "{ repo }/releases/download/v{version}/{name}-{target}{archive-suffix}"
pkg-fmt = "txz"
bin-dir = "package-{version}/{bin}"
"#;

fn context(version: &str) -> BinstallResolutionContext {
    BinstallResolutionContext::new(
        SemverVersion::from_str(version).expect("metadata version parses"),
        BinstallOverrideSet::default(),
    )
}

fn context_with_overrides(
    version: &str,
    overrides: BinstallOverrideSet,
) -> BinstallResolutionContext {
    BinstallResolutionContext::new(
        SemverVersion::from_str(version).expect("metadata version parses"),
        overrides,
    )
}

fn override_manifest(selector: &str) -> CrateManifest {
    let source = format!(
        r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"

[package.metadata.binstall]
pkg-url = "https://example.invalid/default/{{target}}.tar.gz"
pkg-fmt = "tgz"

[package.metadata.binstall.overrides.'{selector}']
pkg-url = "https://example.invalid/versioned/{{target}}.tar.xz"
pkg-fmt = "txz"
"#
    );
    CrateManifest::from_toml(&source).expect("selector metadata parses")
}

fn selected_format(selector: &str, version: &str, target: &str) -> ArchiveFormat {
    let manifest = override_manifest(selector);
    let target = ArtifactTriple::from_str(target).expect("target parses");
    manifest
        .metadata_candidates(&target, &context(version))
        .expect("metadata resolves")
        .remove(0)
        .format()
}

#[test]
fn parses_metadata_and_expands_package_templates() {
    let manifest = CrateManifest::from_toml(PACKAGE).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let candidate = manifest
        .metadata_candidates(&target, &context("1.30.0"))
        .expect("metadata resolves")
        .remove(0);

    assert_eq!(manifest.name(), "demo");
    assert_eq!(manifest.version().to_string(), "1.2.3");
    assert_eq!(manifest.binaries(), &["demo-cli"]);
    assert_eq!(
        candidate.url(),
        "https://github.com/example/demo/releases/download/v1.2.3/demo-x86_64-unknown-linux-gnu.txz"
    );
    assert_eq!(candidate.format(), ArchiveFormat::Txz);
    assert_eq!(candidate.source(), ResolutionSource::CrateMetadata);
    assert_eq!(
        candidate.binary_locators()["demo-cli"],
        BinaryLocator::Exact(
            ArchivePath::new("package-1.2.3/demo-cli".to_owned()).expect("path is safe")
        )
    );
}

#[test]
fn repository_template_uses_the_github_root_and_separate_subcrate_path() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/mono/tree/main/crates/demo"

[package.metadata.binstall]
pkg-url = "{repo}/releases/download/{subcrate}%2Fv{version}/{name}-{target}{archive-suffix}"
pkg-fmt = "tgz"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let candidate = manifest
        .metadata_candidates(&target, &context("1.30.0"))
        .expect("metadata resolves")
        .remove(0);

    assert_eq!(
        candidate.url(),
        "https://github.com/example/mono/releases/download/crates/demo%2Fv1.2.3/demo-x86_64-unknown-linux-gnu.tgz"
    );
}

#[test]
fn github_default_release_paths_try_subcrate_tags_before_named_tags() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/mono/tree/main/crates/demo"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let candidates = GithubRelease::candidates_for(&manifest, &target, manifest.binaries())
        .expect("GitHub candidates resolve");
    let subcrate_tag = candidates
        .iter()
        .position(|candidate| candidate.url().contains("/crates/demo%2F1.2.3/"))
        .expect("subcrate release tag exists");
    let named_tag = candidates
        .iter()
        .position(|candidate| candidate.url().contains("/demo-v1.2.3/"))
        .expect("crate-named release tag exists");

    assert!(subcrate_tag < named_tag);
}

#[test]
fn subcrate_templates_are_skipped_for_repository_roots() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"

[package.metadata.binstall]
pkg-url = "{repo}/releases/download/{subcrate}%2Fv{version}/{name}{archive-suffix}"
pkg-fmt = "tgz"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");

    assert!(
        manifest
            .metadata_candidates(&target, &context("1.30.0"))
            .expect("metadata resolves")
            .is_empty()
    );
}

#[test]
fn exact_target_override_precedes_cfg_overrides() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"

[package.metadata.binstall]
pkg-url = "https://example.invalid/{target}{archive-suffix}"
pkg-fmt = "tgz"

[package.metadata.binstall.overrides.'cfg(target_os = "linux")']
pkg-fmt = "zip"

[package.metadata.binstall.overrides.x86_64-unknown-linux-gnu]
pkg-fmt = "tar.xz"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let candidate = manifest
        .metadata_candidates(&target, &context("1.30.0"))
        .expect("exact override applies")
        .remove(0);

    assert_eq!(candidate.format(), ArchiveFormat::TarXz);
}

#[test]
fn configured_overrides_take_precedence_over_manifest_metadata() {
    let manifest = CrateManifest::from_toml(PACKAGE).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let configured = BinstallOverrideSet::new(
        Some("https://example.invalid/v{version}/{target}{archive-suffix}".to_owned()),
        Some("tar.xz".to_owned()),
        Some("bundle/{bin}".to_owned()),
    );
    let candidate = manifest
        .binstall()
        .candidates_for(
            &manifest,
            &target,
            manifest.binaries(),
            &context_with_overrides("1.30.0", configured),
        )
        .expect("configured metadata resolves")
        .remove(0);

    assert_eq!(
        candidate.url(),
        "https://example.invalid/v1.2.3/x86_64-unknown-linux-gnu.tar.xz"
    );
    assert_eq!(candidate.format(), ArchiveFormat::TarXz);
    assert_eq!(candidate.source(), ResolutionSource::CustomOverride);
    assert_eq!(
        candidate.binary_locators()["demo-cli"],
        BinaryLocator::Exact(ArchivePath::new("bundle/demo-cli".to_owned()).expect("path is safe"))
    );
}

#[test]
fn configured_format_override_marks_github_candidates_custom() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let configured = BinstallOverrideSet::new(None, Some("tar.xz".to_owned()), None);
    let candidate = manifest
        .binstall()
        .candidates_for(
            &manifest,
            &target,
            manifest.binaries(),
            &context_with_overrides("1.30.0", configured),
        )
        .expect("configured format resolves")
        .remove(0);

    assert_eq!(candidate.format(), ArchiveFormat::TarXz);
    assert_eq!(candidate.source(), ResolutionSource::CustomOverride);
}

#[test]
fn first_matching_cfg_override_follows_manifest_order() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"

[package.metadata.binstall]
pkg-url = "https://example.invalid/{target}{archive-suffix}"
pkg-fmt = "tgz"

[package.metadata.binstall.overrides.'cfg(target_os = "linux")']
pkg-fmt = "zip"

[package.metadata.binstall.overrides.'cfg(target_arch = "x86_64")']
pkg-fmt = "tar.xz"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let candidate = manifest
        .metadata_candidates(&target, &context("1.30.0"))
        .expect("first cfg override applies")
        .remove(0);

    assert_eq!(candidate.format(), ArchiveFormat::Zip);
}

#[test]
fn binstall_version_selector_selects_the_matching_metadata_override() {
    let manifest = override_manifest("cfg(binstall_version_at_least = \"1.30\")");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let old = manifest
        .metadata_candidates(&target, &context("1.29.0"))
        .expect("older binstall metadata resolves")
        .remove(0);
    let current = manifest
        .metadata_candidates(&target, &context("1.30.0"))
        .expect("binstall 1.30 metadata resolves")
        .remove(0);

    assert_eq!(
        old.url(),
        "https://example.invalid/default/x86_64-unknown-linux-gnu.tar.gz"
    );
    assert_eq!(old.format(), ArchiveFormat::TarGz);
    assert_eq!(
        current.url(),
        "https://example.invalid/versioned/x86_64-unknown-linux-gnu.tar.xz"
    );
    assert_eq!(current.format(), ArchiveFormat::Txz);
}

#[test]
fn binstall_version_thresholds_support_two_and_three_numeric_components() {
    let cases = [
        (("1.30", "1.29.9"), false),
        (("1.30", "1.30.0"), true),
        (("1.30", "1.30.1"), true),
        (("1.31", "1.30.0"), false),
        (("1.31", "1.31.0"), true),
        (("1.30.1", "1.30.0"), false),
        (("1.30.1", "1.30.1"), true),
        (("1.30.1", "1.30.2"), true),
    ];

    for ((threshold, version), matches) in cases {
        let selector = format!("cfg(binstall_version_at_least = \"{threshold}\")");
        let expected = if matches {
            ArchiveFormat::Txz
        } else {
            ArchiveFormat::TarGz
        };
        assert_eq!(
            selected_format(&selector, version, "x86_64-unknown-linux-gnu"),
            expected,
            "metadata version {version} compared with threshold {threshold}"
        );
    }
}

#[test]
fn binstall_version_selector_composes_with_target_and_boolean_predicates() {
    let linux = "x86_64-unknown-linux-gnu";
    let windows = "x86_64-pc-windows-msvc";
    let all_selector = "cfg(all(target_os = \"linux\", binstall_version_at_least = \"1.30\"))";
    let any_selector = "cfg(any(target_os = \"windows\", binstall_version_at_least = \"1.30\"))";
    let not_selector = "cfg(not(binstall_version_at_least = \"1.30\"))";

    assert_eq!(
        selected_format(all_selector, "1.30.0", linux),
        ArchiveFormat::Txz
    );
    assert_eq!(
        selected_format(all_selector, "1.30.0", windows),
        ArchiveFormat::TarGz
    );
    assert_eq!(
        selected_format(all_selector, "1.29.0", linux),
        ArchiveFormat::TarGz
    );
    assert_eq!(
        selected_format(any_selector, "1.29.0", windows),
        ArchiveFormat::Txz
    );
    assert_eq!(
        selected_format(any_selector, "1.29.0", linux),
        ArchiveFormat::TarGz
    );
    assert_eq!(
        selected_format(not_selector, "1.29.0", linux),
        ArchiveFormat::Txz
    );
    assert_eq!(
        selected_format(not_selector, "1.30.0", linux),
        ArchiveFormat::TarGz
    );
}

#[test]
fn unsupported_cfg_predicates_and_thresholds_report_the_selector() {
    let selectors = [
        "cfg(unknown_key = \"value\")",
        "cfg(binstall_version_at_least = \"1.x\")",
        "cfg(target_feature = \"sse2\")",
    ];

    for selector in selectors {
        let source = format!(
            r#"
[package]
name = "demo"
version = "1.2.3"

[package.metadata.binstall.overrides.'{selector}']
pkg-fmt = "txz"
"#
        );
        let error = CrateManifest::from_toml(&source).expect_err("unsupported cfg must fail");

        assert!(error.to_string().contains(selector), "{error}");
        assert!(
            error.to_string().contains("invalid cfg override"),
            "{error}"
        );
    }
}

#[test]
fn github_release_defaults_include_asset_and_tag_candidates() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let candidates = GithubRelease::candidates_for(&manifest, &target, manifest.binaries())
        .expect("GitHub candidates resolve");
    let expected = "https://github.com/example/demo/releases/download/v1.2.3/demo-x86_64-unknown-linux-gnu-v1.2.3.tar.gz";

    assert_eq!(
        candidates[0].url(),
        "https://github.com/example/demo/releases/download/1.2.3/demo-x86_64-unknown-linux-gnu-v1.2.3.tar.gz"
    );
    assert_eq!(
        candidates[1].url(),
        "https://github.com/example/demo/releases/download/1.2.3/demo-x86_64-unknown-linux-gnu-1.2.3.tar.gz"
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate.url() == expected)
    );
    assert_eq!(candidates[0].source(), ResolutionSource::GithubRelease);
    assert_eq!(candidates[0].format(), ArchiveFormat::TarGz);
    assert!(matches!(
        candidates[0].binary_locators()["demo"],
        BinaryLocator::Search { .. }
    ));
}

#[test]
fn github_release_defaults_retry_a_single_binary_name_after_crate_assets() {
    let source = r#"
[package]
name = "fd-find"
version = "1.2.3"
repository = "https://github.com/example/fd-find"

[[bin]]
name = "fd"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");
    let candidates = GithubRelease::candidates_for(&manifest, &target, manifest.binaries())
        .expect("GitHub candidates resolve");
    let fallback_url = "https://github.com/example/fd-find/releases/download/fd-v1.2.3/fd-x86_64-unknown-linux-gnu-v1.2.3.tar.gz";
    let fallback_index = candidates
        .iter()
        .position(|candidate| candidate.url() == fallback_url)
        .expect("binary-named asset is present");

    assert!(fallback_index > 0);
    assert!(
        candidates[..fallback_index]
            .iter()
            .all(|candidate| !candidate.url().contains("/fd-v1.2.3/"))
    );
    assert!(
        candidates[fallback_index]
            .binary_locators()
            .contains_key("fd")
    );
}

#[test]
fn quickinstall_maps_version_target_and_legacy_release_layout() {
    let manifest = CrateManifest::from_toml(PACKAGE).expect("manifest parses");
    let target = ArtifactTriple::from_str("aarch64-unknown-linux-musl").expect("target parses");
    let candidates = QuickInstall::candidates_for(&manifest, &target, manifest.binaries())
        .expect("QuickInstall candidates resolve");

    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates[0].url(),
        "https://github.com/cargo-bins/cargo-quickinstall/releases/download/demo-1.2.3/demo-1.2.3-aarch64-unknown-linux-musl.tar.gz"
    );
    assert_eq!(
        candidates[1].url(),
        "https://github.com/cargo-bins/cargo-quickinstall/releases/download/demo-1.2.3-aarch64-unknown-linux-musl/demo-1.2.3-aarch64-unknown-linux-musl.tar.gz"
    );
    assert_eq!(candidates[0].format(), ArchiveFormat::TarGz);
    assert_eq!(candidates[0].source(), ResolutionSource::QuickInstall);
    assert_eq!(
        candidates[0].binary_locators()["demo-cli"],
        BinaryLocator::Exact(ArchivePath::new("demo-cli".to_owned()).expect("path is safe"))
    );
}

#[test]
fn architecture_alias_candidates_keep_their_binary_path_mapping() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"

[package.metadata.binstall]
pkg-url = "https://example.invalid/{target-arch}/{bin}{archive-suffix}"
pkg-fmt = "tgz"
bin-dir = "{bin}"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("aarch64-unknown-linux-gnu").expect("target parses");
    let candidates = manifest
        .metadata_candidates(&target, &context("1.30.0"))
        .expect("architecture aliases resolve");

    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates[0].url(),
        "https://example.invalid/aarch64/demo.tgz"
    );
    assert_eq!(
        candidates[1].url(),
        "https://example.invalid/arm64/demo.tgz"
    );
    assert_eq!(
        candidates[1].binary_locators()["demo"],
        BinaryLocator::Exact(ArchivePath::new("demo".to_owned()).expect("path is safe"))
    );
}

#[test]
fn target_templates_use_target_lexicon_and_rustc_os_names() {
    let source = r#"
[package]
name = "demo"
version = "1.2.3"

[package.metadata.binstall]
pkg-url = "https://example.invalid/{target-family}/{os-name}/{target-arch}/{target-libc}/{target-vendor}/{binary-ext}{archive-suffix}"
pkg-fmt = "tgz"
"#;
    let manifest = CrateManifest::from_toml(source).expect("manifest parses");
    let target = ArtifactTriple::from_str("aarch64-apple-darwin").expect("target parses");
    let candidate = manifest
        .metadata_candidates(&target, &context("1.30.0"))
        .expect("target template resolves")
        .remove(0);

    assert_eq!(
        candidate.url(),
        "https://example.invalid/darwin/macos/aarch64/unknown/apple/.tgz"
    );
}

#[test]
fn unsupported_template_fields_and_compile_strategy_fail() {
    let source = PACKAGE.replace("{archive-suffix}", "{unknown}");
    let manifest = CrateManifest::from_toml(&source).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");

    assert!(matches!(
        manifest.metadata_candidates(&target, &context("1.30.0")),
        Err(BinstallError::UnknownTemplateVariable { .. })
    ));
    assert!(matches!(
        BinstallStrategy::parse("compile"),
        Err(BinstallError::UnsupportedStrategy { .. })
    ));
    assert!(BinstallStrategy::parse("quick-install").is_ok());
}

#[test]
fn unsupported_metadata_fields_and_cfg_predicates_are_rejected() {
    let unsupported_field = PACKAGE.replace(
        "pkg-fmt = \"txz\"",
        "pkg-fmt = \"txz\"\ndisabled-strategies = [\"compile\"]",
    );
    let unsupported_cfg = r#"
[package]
name = "demo"
version = "1.2.3"
repository = "https://github.com/example/demo"

[package.metadata.binstall]
pkg-url = "https://example.invalid/{target}{archive-suffix}"

[package.metadata.binstall.overrides.'cfg(feature = "x")']
pkg-fmt = "zip"
"#;

    assert!(CrateManifest::from_toml(&unsupported_field).is_err());
    assert!(CrateManifest::from_toml(unsupported_cfg).is_err());
}

#[test]
fn crate_archive_manifest_is_parsed_without_extracting_files() {
    let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    let mut header = Header::new_gnu();
    header.set_size(PACKAGE.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, "demo-1.2.3/Cargo.toml", PACKAGE.as_bytes())
        .expect("fixture entry writes");
    let archive = builder
        .into_inner()
        .expect("tar finishes")
        .finish()
        .expect("gzip finishes");

    let manifest = CrateManifest::from_crate_archive(&archive).expect("crate metadata reads");

    assert_eq!(manifest.name(), "demo");
    assert_eq!(manifest.version().to_string(), "1.2.3");
    assert_eq!(manifest.binstall().pkg_fmt(), Some("txz"));
}

#[test]
fn metadata_package_urls_require_https() {
    let source = PACKAGE.replace("{ repo }/releases", "http://example.invalid/releases");
    let manifest = CrateManifest::from_toml(&source).expect("metadata parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("target parses");

    assert!(matches!(
        manifest.metadata_candidates(&target, &context("1.30.0")),
        Err(BinstallError::InsecureUrl { .. })
    ));
}
