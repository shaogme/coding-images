use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{read, write},
    io::Write,
    path::Path,
    str::FromStr,
    sync::Arc,
};

use async_trait::async_trait;
use flate2::{Compression, write::GzEncoder};
use hex::encode;
use rust_tool_binstall::{
    BinaryLocator, BinstallOverrideSet, BinstallResolutionContext, CrateManifest, GithubRelease,
    PackageCandidate, QuickInstall,
};
use rust_tool_config::{Config, ToolConfig, ToolKind, VersionPolicy};
use rust_tool_lock::Lockfile;
use rust_tool_model::{ArchiveFormat, ArtifactTriple, ResolutionSource, ToolId};
use rust_tool_net::{
    HttpClient, HttpOptions, HttpRequest, HttpResponse, HttpTransport, TransportError,
};
use rust_tool_resolver::{Resolver, ResolverError, UpdateOptions};
use serde_json::{Value, from_str, json};
use sha2::{Digest, Sha256};
use tar::{Builder, Header};
use tempfile::tempdir;
use xz2::write::XzEncoder;

const LOCK_FIXTURE: &str = include_str!("../../../fixtures/lock-v4.json");
const RUST_TOOLS_FIXTURE: &str = include_str!("../../../fixtures/rust-tools.toml");
const STABLE_DIST_FIXTURE: &str = include_str!("../../../fixtures/rust-dist-stable.toml");
const NIGHTLY_DIST_FIXTURE: &str = include_str!("../../../fixtures/rust-dist-nightly.toml");
const RUSTUP_INIT_FIXTURE: &[u8] = b"rustup-init executable fixture";
const CONFIG: &str = r#"
schema-version = 2
binstall-metadata-version = "1.30.0"
supported-hosts = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[toolchains.stable]
track = "stable"

[profiles.common]
toolchains = ["stable"]

[tools.demo]
kind = "cargo-prebuilt"
crate = "demo"
version = "latest-stable"
commands = ["demo"]
profiles = ["common"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
strategies = ["crate-metadata", "quick-install"]

[tools.demo.version-probe]
argv = ["demo", "--version"]
parser = "semver-token"
"#;

#[derive(Default)]
struct HttpFixture {
    routes: BTreeMap<String, (u16, Vec<u8>)>,
    missing_artifact_status: u16,
}

struct FakeTransport {
    fixture: HttpFixture,
}

impl HttpFixture {
    fn new(missing_artifact_status: u16) -> Self {
        let mut fixture = Self {
            routes: BTreeMap::new(),
            missing_artifact_status,
        };
        fixture.route(
            "https://static.rust-lang.org/dist/channel-rust-stable.toml",
            200,
            STABLE_DIST_FIXTURE.as_bytes().to_vec(),
        );
        fixture.route(
            "https://static.rust-lang.org/dist/channel-rust-1.91.0.toml",
            200,
            STABLE_DIST_FIXTURE.as_bytes().to_vec(),
        );
        fixture.route(
            "https://static.rust-lang.org/dist/channel-rust-nightly.toml",
            200,
            NIGHTLY_DIST_FIXTURE.as_bytes().to_vec(),
        );
        fixture.route(
            "https://static.rust-lang.org/dist/2026-12-01/channel-rust-nightly.toml",
            200,
            NIGHTLY_DIST_FIXTURE.as_bytes().to_vec(),
        );
        fixture
    }

    fn route(&mut self, url: impl Into<String>, status: u16, body: Vec<u8>) {
        self.routes.insert(url.into(), (status, body));
    }

    fn crate_data(
        &mut self,
        crate_name: &str,
        version: &str,
        manifest: &str,
        versions: &[(&str, bool)],
    ) -> Vec<u8> {
        let archive = crate_archive(crate_name, version, manifest);
        let checksum = digest(&archive);
        let version_records = versions
            .iter()
            .map(|(number, yanked)| {
                json!({
                    "num": number,
                    "yanked": yanked,
                    "checksum": if *number == version { checksum.clone() } else { "0".repeat(64) }
                })
            })
            .collect::<Vec<_>>();
        let response = json!({ "versions": version_records });
        self.route(
            format!("https://crates.io/api/v1/crates/{crate_name}/versions"),
            200,
            response.to_string().into_bytes(),
        );
        self.route(
            format!("https://static.crates.io/crates/{crate_name}/{crate_name}-{version}.crate"),
            200,
            archive.clone(),
        );
        archive
    }

    fn client(self) -> Arc<HttpClient> {
        let transport = FakeTransport { fixture: self };
        Arc::new(
            HttpClient::with_transport(HttpOptions::default(), Arc::new(transport))
                .expect("fake HTTP transport is valid"),
        )
    }
}

#[async_trait]
impl HttpTransport for FakeTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let url = request.url().to_string();
        if let Some((status, body)) = self.fixture.routes.get(&url) {
            return Ok(HttpResponse::from_bytes(*status, body.clone()));
        }
        if url.contains("/dist/") && !url.contains("channel-rust-") {
            return Ok(HttpResponse::from_bytes(200, Vec::new()));
        }
        if url.contains("/rustup/archive/") && url.ends_with("/rustup-init") {
            return Ok(HttpResponse::from_bytes(200, RUSTUP_INIT_FIXTURE.to_vec()));
        }
        if url.contains("/releases/download/") || url.contains("artifacts.example/") {
            let body = binary_archive("demo");
            let status = if self.fixture.missing_artifact_status == 200 {
                200
            } else {
                self.fixture.missing_artifact_status
            };
            return Ok(HttpResponse::from_bytes(status, body));
        }
        Ok(HttpResponse::from_bytes(404, b"not found".to_vec()))
    }
}

fn crate_archive(crate_name: &str, version: &str, manifest: &str) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut archive = Builder::new(&mut encoder);
        let mut header = Header::new_gnu();
        header.set_size(manifest.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(
                &mut header,
                Path::new(&format!("{crate_name}-{version}/Cargo.toml")),
                manifest.as_bytes(),
            )
            .expect("append crate manifest fixture");
        archive.finish().expect("finish crate archive fixture");
    }
    encoder.finish().expect("finish gzip fixture")
}

fn binary_archive(path: &str) -> Vec<u8> {
    candidate_archive_for_paths(&[path.to_owned()], ArchiveFormat::TarGz)
}

fn candidate_archive(candidate: &PackageCandidate) -> Vec<u8> {
    let paths = candidate
        .binary_locators()
        .values()
        .map(|locator| match locator {
            BinaryLocator::Exact(path) => path.as_str().to_owned(),
            BinaryLocator::Search { paths, .. } => paths
                .first()
                .expect("search locator includes paths")
                .as_str()
                .to_owned(),
        })
        .collect::<BTreeSet<_>>();
    candidate_archive_for_paths(&paths.into_iter().collect::<Vec<_>>(), candidate.format())
}

fn candidate_archive_for_paths(paths: &[String], format: ArchiveFormat) -> Vec<u8> {
    let mut tar_contents = Vec::new();
    {
        let mut archive = Builder::new(&mut tar_contents);
        for path in paths {
            let mut header = Header::new_gnu();
            header.set_size(6);
            header.set_mode(0o755);
            header.set_cksum();
            archive
                .append_data(&mut header, Path::new(path), &b"binary"[..])
                .expect("append candidate binary");
        }
        archive.finish().expect("finish candidate archive");
    }
    match format {
        ArchiveFormat::TarXz | ArchiveFormat::Txz => {
            let mut encoder = XzEncoder::new(Vec::new(), 6);
            encoder
                .write_all(&tar_contents)
                .expect("write xz archive contents");
            encoder.finish().expect("finish candidate xz")
        }
        ArchiveFormat::TarGz => {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder
                .write_all(&tar_contents)
                .expect("write gzip archive contents");
            encoder.finish().expect("finish candidate gzip")
        }
        _ => tar_contents,
    }
}

fn digest(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    encode(digest.finalize())
}

fn config() -> Config {
    Config::from_toml(CONFIG).expect("test config is valid")
}

fn cargo_manifest(version: &str, pkg_url: &str, bin_dir: &str) -> String {
    format!(
        "[package]\nname = \"demo\"\nversion = \"{version}\"\nrepository = \"https://github.com/example/demo\"\n\n[package.metadata.binstall]\npkg-url = \"{pkg_url}\"\npkg-fmt = \"tar.gz\"\nbin-dir = \"{bin_dir}\"\n\n[[bin]]\nname = \"demo\"\n"
    )
}

fn versioned_cargo_manifest(version: &str) -> String {
    format!(
        r#"
[package]
name = "demo"
version = "{version}"
repository = "https://github.com/example/demo"

[[bin]]
name = "demo"

[package.metadata.binstall]
pkg-url = "https://artifacts.example/default-{{target}}.tar.gz"
pkg-fmt = "tgz"
bin-dir = "{{bin}}"

[package.metadata.binstall.overrides.'cfg(binstall_version_at_least = "1.30")']
pkg-url = "https://artifacts.example/binstall-1.30-{{target}}.tar.xz"
pkg-fmt = "txz"
bin-dir = "{{bin}}"
"#
    )
}

fn old_lock(
    config: &Config,
    crate_checksum: &str,
    artifact_url: &str,
    artifact_digest: &str,
) -> Lockfile {
    let mut value = from_str::<Value>(LOCK_FIXTURE).expect("fixture is JSON");
    value["configDigest"] = Value::String(Lockfile::digest_for_config(config));
    value["tools"] = json!({
        "demo": {
            "version": "1.2.3",
            "provider": "cargo-prebuilt",
            "crate": "demo",
            "crateChecksum": crate_checksum,
            "artifacts": {
                "x86_64-unknown-linux-gnu": {
                    "version": "1.2.3",
                    "url": artifact_url,
                    "sha256": artifact_digest,
                    "format": "tar.gz",
                    "resolution": "crate-metadata",
                    "binaries": { "demo": "demo" }
                },
                "aarch64-unknown-linux-gnu": {
                    "version": "1.2.3",
                    "url": "https://old.example/aarch64.tar.gz",
                    "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "format": "tar.gz",
                    "resolution": "crate-metadata",
                    "binaries": { "demo": "demo" }
                }
            }
        }
    });
    Lockfile::from_json(&value.to_string()).expect("old lock matches test config")
}

#[tokio::test]
async fn latest_stable_ignores_yanked_and_prerelease_versions_and_resolves_each_target() {
    let config = config();
    let crate_manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data(
        "demo",
        "1.2.3",
        &crate_manifest,
        &[("1.2.3", false), ("2.0.0-beta.1", false), ("9.0.0", true)],
    );
    for target in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
        fixture.route(
            format!("https://artifacts.example/{target}.tar.gz"),
            200,
            binary_archive("demo"),
        );
    }
    let resolver = Resolver::new(fixture.client());
    let lock = resolver
        .resolve_update(&config, None, &UpdateOptions::new("2026-12-01T00:00:00Z"))
        .await
        .expect("resolve latest stable package");
    let tool = &lock.tools()[&"demo".parse().expect("valid tool ID")];

    assert_eq!(tool.version.to_string(), "1.2.3");
    assert_eq!(tool.artifacts.len(), 2);
    assert_eq!(
        tool.artifacts["x86_64-unknown-linux-gnu"].resolution,
        ResolutionSource::CrateMetadata
    );
    assert_eq!(
        tool.artifacts["aarch64-unknown-linux-gnu"].url,
        "https://artifacts.example/aarch64-unknown-linux-gnu.tar.gz"
    );
    lock.validate(&config).expect("resolved lock validates");
}

#[tokio::test]
async fn exact_policy_uses_the_requested_non_yanked_version() {
    let config = Config::from_toml(&CONFIG.replace("latest-stable", "1.2.3"))
        .expect("exact test config is valid");
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data(
        "demo",
        "1.2.3",
        &manifest,
        &[("1.2.3", false), ("1.5.0", false)],
    );
    fixture.route(
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    fixture.route(
        "https://artifacts.example/aarch64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    let lock = Resolver::new(fixture.client())
        .resolve_update(&config, None, &UpdateOptions::new("2026-12-01T00:00:00Z"))
        .await
        .expect("resolve exact package version");

    assert_eq!(
        lock.tools()[&"demo".parse().expect("valid tool ID")]
            .version
            .to_string(),
        "1.2.3"
    );
}

#[tokio::test]
async fn exact_yanked_versions_are_rejected() {
    let config = Config::from_toml(&CONFIG.replace("latest-stable", "1.2.3"))
        .expect("exact test config is valid");
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", true)]);
    let error = Resolver::new(fixture.client())
        .resolve_update(&config, None, &UpdateOptions::new("2026-12-01T00:00:00Z"))
        .await
        .expect_err("yanked exact versions must fail");

    assert!(matches!(error, ResolverError::VersionUnavailable { .. }));
}

#[tokio::test]
async fn metadata_candidates_precede_quick_install_candidates() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/missing-{target}.tar.gz",
        "{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
    fixture.route(
        "https://github.com/cargo-bins/cargo-quickinstall/releases/download/demo-1.2.3/demo-1.2.3-x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    fixture.route(
        "https://github.com/cargo-bins/cargo-quickinstall/releases/download/demo-1.2.3-x86_64-unknown-linux-gnu/demo-1.2.3-x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    let resolver = Resolver::new(fixture.client());
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    let current = empty_partial_base(&config, &manifest, "1.2.3");
    let updated = resolver
        .resolve_update(
            &config,
            Some(&current),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target.clone()),
        )
        .await
        .expect("QuickInstall is attempted after metadata candidates");

    assert_eq!(
        updated.tools()[&"demo".parse().expect("valid tool ID")]
            .artifacts["x86_64-unknown-linux-gnu"]
            .resolution,
        ResolutionSource::QuickInstall
    );
}

#[tokio::test]
async fn resolver_uses_configured_binstall_version_for_crate_metadata_overrides() {
    let manifest = versioned_cargo_manifest("1.2.3");
    let target_name = "x86_64-unknown-linux-gnu";

    for (metadata_version, (expected_url, expected_format)) in [
        (
            "1.29.0",
            (
                "https://artifacts.example/default-x86_64-unknown-linux-gnu.tar.gz",
                ArchiveFormat::TarGz,
            ),
        ),
        (
            "1.30.0",
            (
                "https://artifacts.example/binstall-1.30-x86_64-unknown-linux-gnu.tar.xz",
                ArchiveFormat::Txz,
            ),
        ),
    ] {
        let config_source = CONFIG.replace(
            "binstall-metadata-version = \"1.30.0\"",
            &format!("binstall-metadata-version = \"{metadata_version}\""),
        );
        let config = Config::from_toml(&config_source).expect("versioned config is valid");
        let mut fixture = HttpFixture::new(404);
        fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
        if expected_format == ArchiveFormat::Txz {
            fixture.route(
                expected_url,
                200,
                candidate_archive_for_paths(&["demo".to_owned()], ArchiveFormat::Txz),
            );
            fixture.route(
                expected_url.replace(target_name, "aarch64-unknown-linux-gnu"),
                200,
                candidate_archive_for_paths(&["demo".to_owned()], ArchiveFormat::Txz),
            );
        } else {
            fixture.route(expected_url, 200, binary_archive("demo"));
            fixture.route(
                expected_url.replace(target_name, "aarch64-unknown-linux-gnu"),
                200,
                binary_archive("demo"),
            );
        }
        let lock = Resolver::new(fixture.client())
            .resolve_update(&config, None, &UpdateOptions::new("2026-12-01T00:00:00Z"))
            .await
            .expect("configured binstall metadata candidate resolves");
        let artifact =
            &lock.tools()[&"demo".parse().expect("valid tool ID")].artifacts[target_name];

        assert_eq!(artifact.url, expected_url);
        assert_eq!(artifact.format, expected_format);
    }
}

#[tokio::test]
async fn filtered_updates_use_configured_binstall_metadata_version() {
    let config = config();
    let manifest = versioned_cargo_manifest("1.2.3");
    let target_name = "x86_64-unknown-linux-gnu";
    let expected_url = "https://artifacts.example/binstall-1.30-x86_64-unknown-linux-gnu.tar.xz";
    let archive = crate_archive("demo", "1.2.3", &manifest);

    for (update_tool, update_target) in [(true, false), (false, true)] {
        let mut fixture = HttpFixture::new(404);
        fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
        fixture.route(
            expected_url,
            200,
            candidate_archive_for_paths(&["demo".to_owned()], ArchiveFormat::Txz),
        );
        fixture.route(
            expected_url.replace(target_name, "aarch64-unknown-linux-gnu"),
            200,
            candidate_archive_for_paths(&["demo".to_owned()], ArchiveFormat::Txz),
        );
        let current = old_lock(
            &config,
            &digest(&archive),
            "https://old.example/demo.tar.gz",
            &"a".repeat(64),
        );
        let target = ArtifactTriple::from_str(target_name).expect("valid target");
        let mut options = UpdateOptions::new("2026-12-01T00:00:00Z");
        if update_tool {
            options = options.with_tool(ToolId::new("demo").expect("tool ID parses"));
        }
        if update_target {
            options = options.with_artifact_target(target);
        }
        let lock = Resolver::new(fixture.client())
            .resolve_update(&config, Some(&current), &options)
            .await
            .expect("filtered update resolves the configured metadata selector");
        let artifact =
            &lock.tools()[&"demo".parse().expect("valid tool ID")].artifacts[target_name];

        assert_eq!(artifact.url, expected_url);
        assert_eq!(artifact.format, ArchiveFormat::Txz);
    }
}

#[tokio::test]
async fn missing_repository_metadata_falls_back_to_quick_install() {
    let config = config();
    let manifest = "[package]\nname = \"demo\"\nversion = \"1.2.3\"\n\n[[bin]]\nname = \"demo\"\n";
    let mut fixture = HttpFixture::new(404);
    let checksum = digest(&fixture.crate_data("demo", "1.2.3", manifest, &[("1.2.3", false)]));
    let parsed = CrateManifest::from_toml(manifest).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    let candidates = QuickInstall::candidates_for(&parsed, &target, &["demo".to_owned()])
        .expect("QuickInstall candidates resolve");
    for candidate in &candidates {
        fixture.route(candidate.url(), 200, candidate_archive(candidate));
    }
    let current = old_lock(
        &config,
        &checksum,
        "https://old.example/demo.tar.gz",
        &"a".repeat(64),
    );
    let updated = Resolver::new(fixture.client())
        .resolve_update(
            &config,
            Some(&current),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect("QuickInstall is tried when crate metadata has no repository");

    assert_eq!(
        updated.tools()[&"demo".parse().expect("valid tool ID")]
            .artifacts["x86_64-unknown-linux-gnu"]
            .resolution,
        ResolutionSource::QuickInstall
    );
}

#[tokio::test]
async fn invalid_archive_candidate_falls_back_to_quick_install() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/invalid-{target}.tar.gz",
        "{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    let checksum = digest(&fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]));
    fixture.route(
        "https://artifacts.example/invalid-x86_64-unknown-linux-gnu.tar.gz",
        200,
        b"not a tar archive".to_vec(),
    );
    let parsed = CrateManifest::from_toml(&manifest).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    for candidate in QuickInstall::candidates_for(&parsed, &target, &["demo".to_owned()])
        .expect("QuickInstall candidates resolve")
    {
        fixture.route(candidate.url(), 200, candidate_archive(&candidate));
    }
    let current = old_lock(
        &config,
        &checksum,
        "https://old.example/demo.tar.gz",
        &"a".repeat(64),
    );
    let updated = Resolver::new(fixture.client())
        .resolve_update(
            &config,
            Some(&current),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect("an unparseable candidate is skipped");

    assert_eq!(
        updated.tools()[&"demo".parse().expect("valid tool ID")]
            .artifacts["x86_64-unknown-linux-gnu"]
            .resolution,
        ResolutionSource::QuickInstall
    );
}

#[tokio::test]
async fn an_exact_bin_dir_path_must_exist_in_the_archive() {
    let config_text = CONFIG.replace(
        "strategies = [\"crate-metadata\", \"quick-install\"]",
        "strategies = [\"crate-metadata\"]",
    );
    let config = Config::from_toml(&config_text).expect("metadata-only config is valid");
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "missing/{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    let checksum = digest(&fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]));
    fixture.route(
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    fixture.route(
        "https://artifacts.example/aarch64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    let current = old_lock(
        &config,
        &checksum,
        "https://old.example/demo.tar.gz",
        &"a".repeat(64),
    );
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    let error = Resolver::new(fixture.client())
        .resolve_update(
            &config,
            Some(&current),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect_err("a non-existent exact bin-dir path cannot be locked");

    assert!(matches!(error, ResolverError::NoPrebuiltArtifact { .. }));
}

#[tokio::test]
async fn a_candidate_missing_its_exact_binary_falls_back_to_quick_install() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "missing/{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
    fixture.route(
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    let parsed = CrateManifest::from_toml(&manifest).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    for candidate in QuickInstall::candidates_for(&parsed, &target, &["demo".to_owned()])
        .expect("QuickInstall candidates resolve")
    {
        fixture.route(candidate.url(), 200, candidate_archive(&candidate));
    }
    let current = empty_partial_base(&config, &manifest, "1.2.3");
    let updated = Resolver::new(fixture.client())
        .resolve_update(
            &config,
            Some(&current),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect("a candidate missing its binary is skipped");

    assert_eq!(
        updated.tools()[&"demo".parse().expect("valid tool ID")]
            .artifacts["x86_64-unknown-linux-gnu"]
            .resolution,
        ResolutionSource::QuickInstall
    );
}

#[tokio::test]
async fn empty_raw_candidate_falls_back_to_a_nonempty_prebuilt_archive() {
    let config = config();
    let manifest = "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nrepository = \"https://github.com/example/demo\"\n\n[package.metadata.binstall]\npkg-url = \"https://artifacts.example/raw-{target}.bin\"\npkg-fmt = \"bin\"\n\n[[bin]]\nname = \"demo\"\n";
    let mut fixture = HttpFixture::new(404);
    let checksum = digest(&fixture.crate_data("demo", "1.2.3", manifest, &[("1.2.3", false)]));
    fixture.route(
        "https://artifacts.example/raw-x86_64-unknown-linux-gnu.bin",
        200,
        Vec::new(),
    );
    let parsed = CrateManifest::from_toml(manifest).expect("manifest parses");
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    for candidate in QuickInstall::candidates_for(&parsed, &target, &["demo".to_owned()])
        .expect("QuickInstall candidates resolve")
    {
        fixture.route(candidate.url(), 200, candidate_archive(&candidate));
    }
    let current = old_lock(
        &config,
        &checksum,
        "https://old.example/demo.tar.gz",
        &"a".repeat(64),
    );
    let updated = Resolver::new(fixture.client())
        .resolve_update(
            &config,
            Some(&current),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect("empty raw packages are skipped in favor of a valid archive");

    assert_eq!(
        updated.tools()[&"demo".parse().expect("valid tool ID")]
            .artifacts["x86_64-unknown-linux-gnu"]
            .resolution,
        ResolutionSource::QuickInstall
    );
}

#[tokio::test]
async fn binary_url_templates_cannot_split_a_multi_command_tool_into_artifacts() {
    let config_text = CONFIG
        .replace(
            "commands = [\"demo\"]",
            "commands = [\"demo\", \"demo-extra\"]",
        )
        .replace(
            "strategies = [\"crate-metadata\", \"quick-install\"]",
            "strategies = [\"crate-metadata\"]",
        );
    let config = Config::from_toml(&config_text).expect("multi-command config is valid");
    let manifest = format!(
        "{}\n[[bin]]\nname = \"demo-extra\"\n",
        cargo_manifest("1.2.3", "https://artifacts.example/{bin}.tar.gz", "{bin}",)
    );
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
    let error = Resolver::new(fixture.client())
        .resolve_update(&config, None, &UpdateOptions::new("2026-12-01T00:00:00Z"))
        .await
        .expect_err("per-binary URLs cannot satisfy one multi-command lock entry");

    assert!(matches!(
        error,
        ResolverError::PerBinaryArtifactUnsupported { .. }
    ));
}

#[tokio::test]
async fn crate_manifest_name_must_match_the_registry_crate_name() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    )
    .replace("name = \"demo\"", "name = \"another-crate\"");
    let archive = crate_archive("another-crate", "1.2.3", &manifest);
    let checksum = digest(&archive);
    let mut fixture = HttpFixture::new(404);
    fixture.route(
        "https://crates.io/api/v1/crates/demo/versions",
        200,
        json!({
            "versions": [{"num": "1.2.3", "yanked": false, "checksum": checksum}]
        })
        .to_string()
        .into_bytes(),
    );
    fixture.route(
        "https://static.crates.io/crates/demo/demo-1.2.3.crate",
        200,
        archive,
    );
    let error = Resolver::new(fixture.client())
        .resolve_update(&config, None, &UpdateOptions::new("2026-12-01T00:00:00Z"))
        .await
        .expect_err("crate archive names must match the registry selection");

    assert!(matches!(error, ResolverError::CrateManifestMismatch { .. }));
}

#[tokio::test]
async fn no_prebuilt_candidate_returns_an_error() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/missing-{target}.tar.gz",
        "{bin}",
    );
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
    let resolver = Resolver::new(fixture.client());
    let lock = old_lock(
        &config,
        &digest(&crate_archive("demo", "1.2.3", &manifest)),
        "https://artifacts.example/old-x86.tar.gz",
        &"a".repeat(64),
    );
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    let error = resolver
        .resolve_update(
            &config,
            Some(&lock),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect_err("missing prebuilt package must fail");

    let ResolverError::NoPrebuiltArtifact {
        tool,
        package,
        version,
        target: actual_target,
        tried_sources,
    } = error
    else {
        panic!("missing prebuilt package should include candidate diagnostics");
    };
    assert_eq!(tool, "demo");
    assert_eq!(package, "demo");
    assert_eq!(version, "1.2.3");
    assert_eq!(actual_target, "x86_64-unknown-linux-gnu");
    assert!(!tried_sources.is_empty());
    assert!(tried_sources.iter().any(|source| {
        source.contains("https://artifacts.example/missing-x86_64-unknown-linux-gnu.tar.gz")
    }));
}

fn empty_partial_base(config: &Config, manifest: &str, version: &str) -> Lockfile {
    let checksum = digest(&crate_archive("demo", version, manifest));
    old_lock(
        config,
        &checksum,
        "https://artifacts.example/old-x86.tar.gz",
        &"a".repeat(64),
    )
}

#[tokio::test]
async fn partial_update_preserves_unselected_artifacts_and_refreshes_toolchains() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let checksum = digest(&crate_archive("demo", "1.2.3", &manifest));
    let old = old_lock(
        &config,
        &checksum,
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        &digest(b"fixture artifact"),
    );
    let before_arm =
        old.tools()[&"demo".parse().expect("valid tool ID")].artifacts["aarch64-unknown-linux-gnu"]
            .clone();
    let old_toolchains = old.toolchains().clone();
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
    fixture.route(
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    let updated = Resolver::new(fixture.client())
        .resolve_update(
            &config,
            Some(&old),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect("resolve the selected platform only");
    let tool = &updated.tools()[&"demo".parse().expect("valid tool ID")];

    assert_eq!(tool.artifacts.len(), 2);
    assert_eq!(tool.artifacts["aarch64-unknown-linux-gnu"], before_arm);
    assert_ne!(updated.toolchains(), &old_toolchains);
    assert_eq!(
        updated.toolchains()[&"stable".parse().expect("valid ID")].version,
        "1.91.0"
    );
    assert_eq!(
        updated.toolchains()[&"stable".parse().expect("valid ID")]
            .manifest
            .url,
        "https://static.rust-lang.org/dist/channel-rust-1.91.0.toml"
    );
    updated
        .validate(&config)
        .expect("partial lock stays complete");
}

#[tokio::test]
async fn tool_update_re_resolves_all_targets_and_preserves_other_tools() {
    let config_text = CONFIG.replace(
        "[tools.demo.version-probe]",
        "[tools.other]\nkind = \"cargo-prebuilt\"\ncrate = \"other\"\nversion = \"latest-stable\"\ncommands = [\"other\"]\nprofiles = [\"common\"]\ntargets = [\"x86_64-unknown-linux-gnu\", \"aarch64-unknown-linux-gnu\"]\nstrategies = [\"crate-metadata\", \"quick-install\"]\n\n[tools.other.version-probe]\nargv = [\"other\", \"--version\"]\nparser = \"semver-token\"\n\n[tools.demo.version-probe]",
    );
    let config = Config::from_toml(&config_text).expect("two-tool config is valid");
    let old_manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let new_manifest = cargo_manifest(
        "1.3.0",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let old = old_lock(
        &config,
        &digest(&crate_archive("demo", "1.2.3", &old_manifest)),
        "https://old.example/demo-x86.tar.gz",
        &"a".repeat(64),
    );
    let mut old_value =
        from_str::<Value>(&old.to_json().expect("serialize base lock")).expect("base lock is JSON");
    let other_manifest = cargo_manifest(
        "2.1.0",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    )
    .replace("name = \"demo\"", "name = \"other\"");
    let other_checksum = digest(&crate_archive("other", "2.1.0", &other_manifest));
    old_value["tools"]["other"] = json!({
        "version": "2.1.0",
        "provider": "cargo-prebuilt",
        "crate": "other",
        "crateChecksum": other_checksum,
        "artifacts": {
            "x86_64-unknown-linux-gnu": {
                "version": "2.1.0",
                "url": "https://other.example/x86.tar.gz",
                "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "format": "tar.gz",
                "resolution": "crate-metadata",
                "binaries": { "other": "other" }
            },
            "aarch64-unknown-linux-gnu": {
                "version": "2.1.0",
                "url": "https://other.example/arm.tar.gz",
                "sha256": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
                "format": "tar.gz",
                "resolution": "crate-metadata",
                "binaries": { "other": "other" }
            }
        }
    });
    let old = Lockfile::from_json(&old_value.to_string()).expect("two-tool lock is valid");
    let old_other = old.tools()[&"other".parse().expect("valid tool ID")].clone();
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data(
        "demo",
        "1.3.0",
        &new_manifest,
        &[("1.2.3", false), ("1.3.0", false)],
    );
    for target in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
        fixture.route(
            format!("https://artifacts.example/{target}.tar.gz"),
            200,
            binary_archive("demo"),
        );
    }
    let updated = Resolver::new(fixture.client())
        .resolve_update(
            &config,
            Some(&old),
            &UpdateOptions::new("2026-12-01T00:00:00Z")
                .with_tool("demo".parse().expect("valid tool ID")),
        )
        .await
        .expect("update all platforms for one tool");

    assert_eq!(
        updated.tools()[&"demo".parse().expect("valid tool ID")]
            .version
            .to_string(),
        "1.3.0"
    );
    assert_eq!(
        updated.tools()[&"other".parse().expect("valid tool ID")],
        old_other
    );
    assert_eq!(
        updated.tools()[&"demo".parse().expect("valid tool ID")]
            .artifacts
            .values()
            .map(|artifact| artifact.version.to_string())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["1.3.0".to_owned()])
    );
    assert_eq!(
        updated.toolchains()[&"stable".parse().expect("valid ID")].version,
        "1.91.0"
    );
    updated
        .validate(&config)
        .expect("updated lock stays complete");
}

#[tokio::test]
async fn partial_version_change_refuses_to_update_the_lockfile() {
    let config = config();
    let old_manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let new_manifest = cargo_manifest(
        "1.3.0",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let old_checksum = digest(&crate_archive("demo", "1.2.3", &old_manifest));
    let old = old_lock(
        &config,
        &old_checksum,
        "https://artifacts.example/old-x86.tar.gz",
        &"a".repeat(64),
    );
    let directory = tempdir().expect("create temporary directory");
    let lock_path = directory.path().join("rust-tools.lock.json");
    let old_bytes = old.to_json().expect("serialize old lock");
    write(&lock_path, &old_bytes).expect("write old lock");
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data(
        "demo",
        "1.3.0",
        &new_manifest,
        &[("1.2.3", false), ("1.3.0", false)],
    );
    fixture.route(
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    let error = Resolver::new(fixture.client())
        .update_file(
            &config,
            &lock_path,
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect_err("one platform cannot change the shared tool version");

    assert!(matches!(error, ResolverError::PartialVersionChanged { .. }));
    assert_eq!(
        read(&lock_path).expect("read old lock"),
        old_bytes.as_bytes()
    );
}

#[tokio::test]
async fn filtered_check_detects_stale_toolchains_without_writing() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let checksum = digest(&crate_archive("demo", "1.2.3", &manifest));
    let old = old_lock(
        &config,
        &checksum,
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        &digest(b"fixture artifact"),
    );
    let directory = tempdir().expect("create temporary directory");
    let lock_path = directory.path().join("rust-tools.lock.json");
    let old_bytes = old.to_json().expect("serialize old lock");
    write(&lock_path, &old_bytes).expect("write old lock");
    let mut fixture = HttpFixture::new(404);
    fixture.crate_data("demo", "1.2.3", &manifest, &[("1.2.3", false)]);
    fixture.route(
        "https://artifacts.example/x86_64-unknown-linux-gnu.tar.gz",
        200,
        binary_archive("demo"),
    );
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid target");
    let error = Resolver::new(fixture.client())
        .update_file(
            &config,
            &lock_path,
            &UpdateOptions::new("2026-12-02T00:00:00Z")
                .with_artifact_target(target)
                .with_check_only(true),
        )
        .await
        .expect_err("filtered check must detect stale toolchain locks");

    assert!(matches!(error, ResolverError::LockOutOfDate));
    assert_eq!(read(&lock_path).expect("read lock"), old_bytes.as_bytes());
}

#[tokio::test]
async fn unsupported_artifact_target_is_rejected_without_touching_the_lockfile() {
    let config = config();
    let manifest = cargo_manifest(
        "1.2.3",
        "https://artifacts.example/{target}.tar.gz",
        "{bin}",
    );
    let checksum = digest(&crate_archive("demo", "1.2.3", &manifest));
    let old = old_lock(
        &config,
        &checksum,
        "https://old.example/x86.tar.gz",
        &"a".repeat(64),
    );
    let target = ArtifactTriple::from_str("x86_64-unknown-linux-musl").expect("valid target");
    let error = Resolver::new(HttpFixture::new(404).client())
        .resolve_update(
            &config,
            Some(&old),
            &UpdateOptions::new("2026-12-01T00:00:00Z").with_artifact_target(target),
        )
        .await
        .expect_err("unconfigured targets cannot be partially updated");

    assert!(matches!(
        error,
        ResolverError::UnconfiguredArtifactTarget { .. }
    ));
}

#[tokio::test]
async fn all_migration_tools_and_both_rustup_hosts_resolve_from_fixtures() {
    let config = Config::from_toml(RUST_TOOLS_FIXTURE).expect("migration config is valid");
    let mut fixture = migration_fixture(&config);
    let stable_release_manifest = format!("{STABLE_DIST_FIXTURE}\n# release-specific response\n");
    fixture.route(
        "https://static.rust-lang.org/dist/channel-rust-1.91.0.toml",
        200,
        stable_release_manifest.as_bytes().to_vec(),
    );
    let lock = Resolver::new(fixture.client())
        .resolve_update(&config, None, &UpdateOptions::new("2026-12-02T00:00:00Z"))
        .await
        .expect("all configured tools resolve from fixture sources");

    assert_eq!(lock.tools().len(), config.tools().len());
    assert_eq!(lock.toolchains().len(), config.toolchains().len());
    assert_eq!(
        lock.toolchains()[&"stable".parse().expect("valid ID")]
            .manifest
            .url,
        "https://static.rust-lang.org/dist/channel-rust-1.91.0.toml"
    );
    assert_eq!(
        lock.toolchains()[&"stable".parse().expect("valid ID")]
            .manifest
            .sha256
            .to_string(),
        digest(stable_release_manifest.as_bytes())
    );
    assert_eq!(
        lock.toolchains()[&"nightly".parse().expect("valid ID")]
            .manifest
            .url,
        "https://static.rust-lang.org/dist/2026-12-01/channel-rust-nightly.toml"
    );
    assert_eq!(
        lock.tools()[&"rustup".parse().expect("valid ID")]
            .artifacts
            .len(),
        2
    );
    assert_eq!(
        lock.tools()[&"wasmi_cli".parse().expect("valid ID")]
            .artifacts
            .len(),
        2
    );
    lock.validate(&config).expect("migration lock is complete");
}

#[tokio::test]
async fn empty_rustup_binary_is_rejected_even_when_its_sidecar_matches() {
    let config = Config::from_toml(RUST_TOOLS_FIXTURE).expect("migration config is valid");
    let mut fixture = migration_fixture(&config);
    fixture.route(
        "https://static.rust-lang.org/rustup/archive/1.29.0/x86_64-unknown-linux-gnu/rustup-init",
        200,
        Vec::new(),
    );
    fixture.route(
        "https://static.rust-lang.org/rustup/archive/1.29.0/x86_64-unknown-linux-gnu/rustup-init.sha256",
        200,
        format!("{}  rustup-init\n", digest(b"")).into_bytes(),
    );
    let error = Resolver::new(fixture.client())
        .resolve_update(&config, None, &UpdateOptions::new("2026-12-02T00:00:00Z"))
        .await
        .expect_err("matching checksums do not make empty binaries usable");

    assert!(matches!(error, ResolverError::EmptyArtifact { .. }));
}

fn migration_fixture(config: &Config) -> HttpFixture {
    let mut fixture = HttpFixture::new(200);
    for (tool_id, tool) in config.tools() {
        match tool.kind() {
            ToolKind::CargoPrebuilt => {
                let crate_name = tool.crate_name().expect("Cargo tool has a crate name");
                let version = match tool.version() {
                    VersionPolicy::Exact(version) => version.to_string(),
                    VersionPolicy::LatestStable => "1.0.0".to_owned(),
                };
                let repository = tool.repository().map_or_else(
                    || format!("https://github.com/example/{crate_name}"),
                    |value| format!("https://github.com/{value}"),
                );
                let mut manifest = format!(
                    "[package]\nname = \"{crate_name}\"\nversion = \"{version}\"\nrepository = \"{repository}\"\n"
                );
                for command in tool.commands() {
                    manifest.push_str(&format!("\n[[bin]]\nname = \"{command}\"\n"));
                }
                fixture.crate_data(crate_name, &version, &manifest, &[(&version, false)]);
                let parsed_manifest =
                    CrateManifest::from_toml(&manifest).expect("Cargo fixture manifest parses");
                let binaries = tool
                    .commands()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>();
                let configured_overrides = tool.binstall().map(|overrides| {
                    BinstallOverrideSet::new(
                        overrides.pkg_url().map(str::to_owned),
                        overrides.pkg_fmt().map(str::to_owned),
                        overrides.bin_dir().map(str::to_owned),
                    )
                });
                let context = BinstallResolutionContext::new(
                    config.binstall_metadata_version().clone(),
                    configured_overrides.unwrap_or_default(),
                );
                for target in tool.targets() {
                    let candidates = parsed_manifest
                        .metadata_candidates_for(target, &binaries, &context)
                        .expect("Cargo fixture candidates resolve");
                    if let Some(candidate) = candidates.into_iter().next() {
                        fixture.route(candidate.url(), 200, candidate_archive(&candidate));
                    }
                }
            }
            ToolKind::GithubRelease => add_github_fixture(&mut fixture, tool_id.as_str(), tool),
            ToolKind::RustupDist => {
                let repository = tool.repository().expect("Rustup has a GitHub repository");
                fixture.route(
                    github_tags_url(repository),
                    200,
                    json!([
                        { "name": "1.29.0" },
                        { "name": "1.4.0" },
                        { "name": "1.30.0-beta.1" }
                    ])
                    .to_string()
                    .into_bytes(),
                );
                for target in tool.targets() {
                    fixture.route(
                        format!(
                            "https://static.rust-lang.org/rustup/archive/1.29.0/{target}/rustup-init"
                        ),
                        200,
                        RUSTUP_INIT_FIXTURE.to_vec(),
                    );
                    fixture.route(
                        format!(
                            "https://static.rust-lang.org/rustup/archive/1.29.0/{target}/rustup-init.sha256"
                        ),
                        200,
                        format!("{}  rustup-init\n", digest(RUSTUP_INIT_FIXTURE)).into_bytes(),
                    );
                }
            }
        }
    }
    fixture
}

fn add_github_fixture(fixture: &mut HttpFixture, tool_id: &str, tool: &ToolConfig) {
    let version = match tool.version() {
        VersionPolicy::Exact(version) => version.to_string(),
        VersionPolicy::LatestStable => "1.0.0".to_owned(),
    };
    let repository = tool.repository().expect("GitHub tool has a repository");
    let manifest_source = format!(
        "[package]\nname = \"{tool_id}\"\nversion = \"{version}\"\nrepository = \"https://github.com/{repository}\"\n{}",
        tool.commands()
            .iter()
            .map(|command| format!("\n[[bin]]\nname = \"{command}\"\n"))
            .collect::<String>()
    );
    let manifest = CrateManifest::from_toml(&manifest_source).expect("release manifest parses");
    let mut assets = Vec::new();
    let binaries = tool
        .commands()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    for target in tool.targets() {
        let candidate = GithubRelease::candidates_for(&manifest, target, &binaries)
            .expect("release candidates resolve")
            .into_iter()
            .next()
            .expect("GitHub candidate exists");
        let archive = candidate_archive(&candidate);
        assets.push(json!({
            "browser_download_url": candidate.url(),
            "digest": format!("sha256:{}", digest(&archive))
        }));
        fixture.route(candidate.url(), 200, archive);
    }
    let release = json!([{
        "tag_name": version,
        "prerelease": false,
        "draft": false,
        "assets": assets
    }]);
    fixture.route(
        github_release_url(repository),
        200,
        release.to_string().into_bytes(),
    );
}

fn github_release_url(repository: &str) -> String {
    format!("https://api.github.com/repos/{repository}/releases?per_page=100&page=1")
}

fn github_tags_url(repository: &str) -> String {
    format!("https://api.github.com/repos/{repository}/tags?per_page=100&page=1")
}
