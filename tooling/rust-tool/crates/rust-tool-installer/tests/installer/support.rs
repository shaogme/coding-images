#[path = "support/runner.rs"]
mod runner;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{Cursor, ErrorKind},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use flate2::{Compression, write::GzEncoder};
use hex::encode;
use rust_tool_config::{Config, ToolKind};
use rust_tool_installer::{
    CommandOutput, CommandRequest, CommandRunner, InstallFileSystem, InstallOptions, Installer,
    InstallerError, OsInstallFileSystem,
};
use rust_tool_lock::{
    LockedComponent, Lockfile, ToolArtifactLock, ToolLock, ToolchainHostLock, ToolchainLock,
};
use rust_tool_model::{
    ArchiveFormat, ArchivePath, CommandId, HostTriple, ProfilePlan, ResolutionSource,
    SemverVersion, Sha256Digest, ToolId, ToolchainId,
};
use rust_tool_net::{
    HttpClient, HttpOptions, HttpRequest, HttpResponse, HttpTransport, TransportError,
};
use sha2::{Digest, Sha256};
use tar::{Builder, Header};
use tempfile::{TempDir, tempdir};
use tokio::fs::File as AsyncFile;

const CONFIG_SOURCE: &str = r#"
schema-version = 2
binstall-metadata-version = "1.30.0"
supported-hosts = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[toolchains.stable]
track = "stable"
components = ["clippy", "rustfmt"]

[toolchains.nightly]
track = "nightly"
components = ["clippy", "miri", "rustfmt"]

[profiles.test]
toolchains = ["stable", "nightly"]
rust-targets = ["wasm32-unknown-unknown"]

[tools."cargo-edit"]
kind = "cargo-prebuilt"
crate = "cargo-edit"
version = "0.13.14"
commands = ["cargo-add", "cargo-rm", "cargo-upgrade"]
profiles = ["test"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
strategies = ["crate-metadata"]

[tools."cargo-edit".version-probe]
argv = ["cargo", "upgrade", "--version"]
parser = "semver-token"

[tools."cargo-bloat"]
kind = "cargo-prebuilt"
crate = "cargo-bloat"
version = "0.3.0"
commands = ["cargo-bloat"]
profiles = ["test"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
strategies = ["crate-metadata"]

[tools."cargo-bloat".version-probe]
argv = ["cargo", "bloat", "--version"]
parser = "semver-token"

[tools.rustup]
kind = "rustup-dist"
repository = "rust-lang/rustup"
version = "latest-stable"
commands = ["rustup"]
profiles = ["test"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]

[tools.rustup.version-probe]
argv = ["rustup", "--version"]
parser = "semver-token"
"#;

const CARGO_BLOAT_CONFIG: &str = r#"[tools."cargo-bloat"]
kind = "cargo-prebuilt"
crate = "cargo-bloat"
version = "0.3.0"
commands = ["cargo-bloat"]
profiles = ["test"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
strategies = ["crate-metadata"]

[tools."cargo-bloat".version-probe]
argv = ["cargo", "bloat", "--version"]
parser = "semver-token"
"#;

#[derive(Clone)]
struct FixtureTransport {
    responses: BTreeMap<String, Vec<u8>>,
}

#[async_trait]
impl HttpTransport for FixtureTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let url = request.url().to_string();
        let Some(body) = self.responses.get(&url) else {
            return Err(TransportError::permanent(format!("no fixture for {url}")));
        };
        Ok(HttpResponse::from_bytes(200, body.clone()))
    }
}

pub struct Fixture {
    config: Config,
    lock: Lockfile,
    plan: ProfilePlan,
    options: InstallOptions,
    prefix: PathBuf,
    rustup_home: PathBuf,
    _temporary: TempDir,
    transport: Arc<FixtureTransport>,
}

#[derive(Default)]
pub(super) struct FixtureRunner {
    runner: runner::FixtureRunner,
}

impl FixtureRunner {
    pub(super) fn failing_toolchain_install() -> Self {
        Self {
            runner: runner::FixtureRunner::failing_toolchain_install(),
        }
    }

    pub(super) fn missing_miri() -> Self {
        Self {
            runner: runner::FixtureRunner::missing_miri(),
        }
    }

    pub(super) fn missing_target() -> Self {
        Self {
            runner: runner::FixtureRunner::missing_target(),
        }
    }
}

#[async_trait]
impl CommandRunner for FixtureRunner {
    async fn run(&self, request: &CommandRequest) -> Result<CommandOutput, String> {
        self.runner.run(request).await
    }
}

impl Fixture {
    pub fn installer(self) -> (Self, Installer<OsInstallFileSystem, FixtureRunner>) {
        let client = self.http_client();
        let installer =
            Installer::with_components(client, OsInstallFileSystem, FixtureRunner::default());
        (self, installer)
    }

    pub fn http_client(&self) -> HttpClient {
        HttpClient::with_transport(HttpOptions::default(), self.transport.clone())
            .expect("fixture HTTP client builds")
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn lock(&self) -> &Lockfile {
        &self.lock
    }

    pub fn plan(&self) -> &ProfilePlan {
        &self.plan
    }

    pub fn options(&self) -> &InstallOptions {
        &self.options
    }

    pub fn prefix(&self) -> &Path {
        &self.prefix
    }

    pub fn rustup_home(&self) -> &Path {
        &self.rustup_home
    }

    pub fn replace_lock(&mut self, lock: Lockfile) {
        self.lock = lock;
    }

    pub fn remove_cargo_bloat(&mut self) {
        let source = CONFIG_SOURCE.replace(CARGO_BLOAT_CONFIG, "");
        assert_ne!(source, CONFIG_SOURCE, "cargo-bloat config is present");
        let config = Config::from_toml(&source).expect("config without cargo-bloat is valid");
        let mut tools = self.lock.tools().clone();
        tools.remove(&tool_id("cargo-bloat"));
        let lock = Lockfile::new(
            &config,
            self.lock.generated_at(),
            self.lock.toolchains().clone(),
            tools,
        );
        let plan = config
            .profile_plan(&self.plan.profile, &self.plan.host)
            .expect("profile plan without cargo-bloat builds");
        self.config = config;
        self.lock = lock;
        self.plan = plan;
    }

    pub fn use_nightly_only_profile(&mut self) {
        let source = CONFIG_SOURCE.replace(
            "toolchains = [\"stable\", \"nightly\"]",
            "toolchains = [\"nightly\"]",
        );
        assert_ne!(source, CONFIG_SOURCE, "fixture profile includes stable");
        let config = Config::from_toml(&source).expect("nightly-only fixture config is valid");
        let mut toolchains = self.lock.toolchains().clone();
        toolchains
            .get_mut(&toolchain_id("stable"))
            .expect("stable toolchain lock exists")
            .targets
            .clear();
        self.lock = Lockfile::new(
            &config,
            self.lock.generated_at(),
            toolchains,
            self.lock.tools().clone(),
        );
        self.plan = config
            .profile_plan(&self.plan.profile, &self.plan.host)
            .expect("nightly-only profile plan builds");
        self.config = config;
    }
}

pub struct FailOnRenameFileSystem {
    failure_destination: Option<PathBuf>,
    cross_device_entry: Option<OsString>,
    failed: Arc<AtomicBool>,
}

impl FailOnRenameFileSystem {
    pub fn new(failure_destination: impl Into<PathBuf>) -> Self {
        Self {
            failure_destination: Some(failure_destination.into()),
            cross_device_entry: None,
            failed: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cross_device_rustup_home_entry(name: impl Into<OsString>) -> (Self, Arc<AtomicBool>) {
        let failed = Arc::new(AtomicBool::new(false));
        let filesystem = Self {
            failure_destination: None,
            cross_device_entry: Some(name.into()),
            failed: Arc::clone(&failed),
        };
        (filesystem, failed)
    }
}

#[async_trait]
impl InstallFileSystem for FailOnRenameFileSystem {
    type DownloadWriter = AsyncFile;
    type Reader = File;
    type Writer = File;

    async fn create_download_file(
        &self,
        path: &Path,
    ) -> Result<Self::DownloadWriter, InstallerError> {
        OsInstallFileSystem.create_download_file(path).await
    }

    async fn sync_download_file(
        &self,
        file: &mut Self::DownloadWriter,
        path: &Path,
    ) -> Result<(), InstallerError> {
        OsInstallFileSystem.sync_download_file(file, path).await
    }

    fn create_directory(&self, path: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.create_directory(path)
    }

    fn create_temporary_directory(
        &self,
        parent: &Path,
        prefix: &str,
    ) -> Result<PathBuf, InstallerError> {
        OsInstallFileSystem.create_temporary_directory(parent, prefix)
    }

    fn create_file(&self, path: &Path) -> Result<Self::Writer, InstallerError> {
        OsInstallFileSystem.create_file(path)
    }

    fn open_file(&self, path: &Path) -> Result<Self::Reader, InstallerError> {
        OsInstallFileSystem.open_file(path)
    }

    fn copy_file(&self, source: &Path, destination: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.copy_file(source, destination)
    }

    fn path_exists(&self, path: &Path) -> Result<bool, InstallerError> {
        OsInstallFileSystem.path_exists(path)
    }

    fn file_exists(&self, path: &Path) -> Result<bool, InstallerError> {
        OsInstallFileSystem.file_exists(path)
    }

    fn directory_exists(&self, path: &Path) -> Result<bool, InstallerError> {
        OsInstallFileSystem.directory_exists(path)
    }

    fn read_directory(&self, path: &Path) -> Result<Vec<OsString>, InstallerError> {
        OsInstallFileSystem.read_directory(path)
    }

    fn set_directory_accessible(&self, path: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.set_directory_accessible(path)
    }

    fn set_tree_accessible(&self, path: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.set_tree_accessible(path)
    }

    fn is_symlink(&self, path: &Path) -> Result<bool, InstallerError> {
        OsInstallFileSystem.is_symlink(path)
    }

    fn is_executable(&self, path: &Path) -> Result<bool, InstallerError> {
        OsInstallFileSystem.is_executable(path)
    }

    fn set_executable(&self, path: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.set_executable(path)
    }

    fn read_link(&self, path: &Path) -> Result<PathBuf, InstallerError> {
        OsInstallFileSystem.read_link(path)
    }

    fn create_symlink(&self, target: &Path, link: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.create_symlink(target, link)
    }

    fn rename(&self, source: &Path, destination: &Path) -> Result<(), InstallerError> {
        let is_rustup_backup_entry =
            destination
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| {
                    name.to_string_lossy()
                        .starts_with(".rust-tool-rustup-backup-")
                });
        if self.cross_device_entry.as_ref().is_some_and(|name| {
            is_rustup_backup_entry && destination.file_name() == Some(name.as_os_str())
        }) && !self.failed.swap(true, Ordering::SeqCst)
        {
            return Err(InstallerError::Io {
                path: destination.to_path_buf(),
                source: ErrorKind::CrossesDevices.into(),
            });
        }
        if self.failure_destination.as_deref() == Some(destination)
            && !self.failed.swap(true, Ordering::SeqCst)
        {
            return Err(InstallerError::Verification {
                command: "injected rename failure".to_owned(),
                message: destination.display().to_string(),
            });
        }
        OsInstallFileSystem.rename(source, destination)
    }

    fn remove_file(&self, path: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.remove_file(path)
    }

    fn remove_directory(&self, path: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.remove_directory(path)
    }

    fn sync_file(&self, file: &mut Self::Writer, path: &Path) -> Result<(), InstallerError> {
        OsInstallFileSystem.sync_file(file, path)
    }
}

pub struct FixtureFactory;

impl FixtureFactory {
    pub fn create() -> Fixture {
        make_fixture()
    }

    pub fn with_edit_archive(edit_archive: Vec<u8>) -> Fixture {
        make_fixture_with_edit_archive(edit_archive)
    }
}

fn make_fixture() -> Fixture {
    make_fixture_with_edit_archive(cargo_edit_archive())
}

struct ToolchainLockSpec<'a> {
    id: &'a str,
    version: &'a str,
    compiler_version: &'a str,
    extensions: &'a [&'a str],
    hosts: &'a [&'a str],
}

fn make_fixture_with_edit_archive(edit_archive: Vec<u8>) -> Fixture {
    let temporary = tempdir().expect("temporary directory is available");
    let prefix = temporary.path().join("prefix");
    let rustup_home = temporary.path().join("rustup-home");
    let config = Config::from_toml(CONFIG_SOURCE).expect("fixture config is valid");
    let mut responses = BTreeMap::new();
    let mut tools = BTreeMap::new();
    let hosts = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"];
    let edit_version = version("0.13.14");
    let edit_digest = digest(&edit_archive);
    let mut edit_artifacts = BTreeMap::new();
    for host in hosts {
        let url = format!("https://fixture.invalid/tools/cargo-edit/{host}.tar.gz");
        responses.insert(url.clone(), edit_archive.clone());
        edit_artifacts.insert(
            host.to_owned(),
            ToolArtifactLock {
                version: edit_version.clone(),
                url,
                sha256: edit_digest.clone(),
                format: ArchiveFormat::TarGz,
                resolution: ResolutionSource::CrateMetadata,
                binaries: BTreeMap::from([
                    (command("cargo-add"), archive_path("bin/cargo-add")),
                    (command("cargo-rm"), archive_path("bin/cargo-rm")),
                    (command("cargo-upgrade"), archive_path("bin/cargo-upgrade")),
                ]),
            },
        );
    }
    tools.insert(
        tool_id("cargo-edit"),
        ToolLock {
            version: edit_version,
            provider: ToolKind::CargoPrebuilt,
            crate_name: Some("cargo-edit".to_owned()),
            crate_checksum: Some(digest(b"cargo-edit crate metadata")),
            repository: None,
            release_tag: None,
            artifacts: edit_artifacts,
        },
    );

    let bloat_version = version("0.3.0");
    let bloat_archive = single_binary_archive("cargo-bloat", "cargo-bloat 0.3.0");
    let bloat_digest = digest(&bloat_archive);
    let mut bloat_artifacts = BTreeMap::new();
    for host in hosts {
        let url = format!("https://fixture.invalid/tools/cargo-bloat/{host}.tar.gz");
        responses.insert(url.clone(), bloat_archive.clone());
        bloat_artifacts.insert(
            host.to_owned(),
            ToolArtifactLock {
                version: bloat_version.clone(),
                url,
                sha256: bloat_digest.clone(),
                format: ArchiveFormat::TarGz,
                resolution: ResolutionSource::CrateMetadata,
                binaries: BTreeMap::from([(
                    command("cargo-bloat"),
                    archive_path("bin/cargo-bloat"),
                )]),
            },
        );
    }
    tools.insert(
        tool_id("cargo-bloat"),
        ToolLock {
            version: bloat_version,
            provider: ToolKind::CargoPrebuilt,
            crate_name: Some("cargo-bloat".to_owned()),
            crate_checksum: Some(digest(b"cargo-bloat crate metadata")),
            repository: None,
            release_tag: None,
            artifacts: bloat_artifacts,
        },
    );

    let rustup_version = version("1.29.3");
    let rustup_archive = rustup_archive();
    let rustup_digest = digest(&rustup_archive);
    let mut rustup_artifacts = BTreeMap::new();
    for host in hosts {
        let url = format!("https://fixture.invalid/rustup/{host}/rustup-init");
        responses.insert(url.clone(), rustup_archive.clone());
        rustup_artifacts.insert(
            host.to_owned(),
            ToolArtifactLock {
                version: rustup_version.clone(),
                url,
                sha256: rustup_digest.clone(),
                format: ArchiveFormat::Raw,
                resolution: ResolutionSource::RustupDist,
                binaries: BTreeMap::from([(command("rustup"), archive_path("rustup-init"))]),
            },
        );
    }
    tools.insert(
        tool_id("rustup"),
        ToolLock {
            version: rustup_version,
            provider: ToolKind::RustupDist,
            crate_name: None,
            crate_checksum: None,
            repository: Some("rust-lang/rustup".to_owned()),
            release_tag: None,
            artifacts: rustup_artifacts,
        },
    );

    let mut toolchains = BTreeMap::new();
    toolchains.insert(
        toolchain_id("stable"),
        toolchain_lock(
            &ToolchainLockSpec {
                id: "stable",
                version: "1.80.0",
                compiler_version: "1.80.0",
                extensions: &["clippy", "rustfmt"],
                hosts: &hosts,
            },
            &mut responses,
        ),
    );
    toolchains.insert(
        toolchain_id("nightly"),
        toolchain_lock(
            &ToolchainLockSpec {
                id: "nightly",
                version: "nightly-2026-11-30",
                compiler_version: "1.81.0-nightly",
                extensions: &["clippy", "miri", "rustfmt"],
                hosts: &hosts,
            },
            &mut responses,
        ),
    );
    let lock = Lockfile::new(&config, "2026-11-30T00:00:00Z", toolchains, tools);
    let host = HostTriple::from_str(hosts[0]).expect("host triple parses");
    let profile = "test".parse().expect("profile ID parses");
    let plan = config
        .profile_plan(&profile, &host)
        .expect("profile plan builds");
    let transport = Arc::new(FixtureTransport { responses });

    Fixture {
        config,
        lock,
        plan,
        options: InstallOptions::new(&prefix).with_rustup_home(&rustup_home),
        prefix,
        rustup_home,
        _temporary: temporary,
        transport,
    }
}

fn toolchain_lock(
    spec: &ToolchainLockSpec<'_>,
    responses: &mut BTreeMap<String, Vec<u8>>,
) -> ToolchainLock {
    let mut host_locks = BTreeMap::new();
    for host in spec.hosts {
        let mut components = BTreeMap::new();
        for component in ["cargo", "rust-std", "rustc"]
            .into_iter()
            .chain(spec.extensions.iter().copied())
        {
            let package = dist_package(component);
            let archive_name = if package == "rust-src" {
                "rust-src".to_owned()
            } else {
                format!("{package}-{host}")
            };
            let url = format!(
                "https://static.rust-lang.org/dist/2026-11-30/{}/{archive_name}.tar.xz",
                spec.id
            );
            let digest_source = format!("component archive {} {host} {component}", spec.id);
            responses.insert(url.clone(), digest_source.as_bytes().to_vec());
            components.insert(
                component.to_owned(),
                locked_component(url, digest_source.as_bytes()),
            );
        }
        host_locks.insert(host.to_string(), ToolchainHostLock { components });
    }
    let target = "wasm32-unknown-unknown";
    let target_url = format!(
        "https://static.rust-lang.org/dist/2026-11-30/{}/rust-std-{target}.tar.xz",
        spec.id
    );
    let target_archive = format!("component archive {} {target} rust-std", spec.id);
    responses.insert(target_url.clone(), target_archive.as_bytes().to_vec());
    let targets = BTreeMap::from([(
        target.to_owned(),
        ToolchainHostLock {
            components: BTreeMap::from([(
                "rust-std".to_owned(),
                locked_component(target_url, target_archive.as_bytes()),
            )]),
        },
    )]);
    let manifest_url = if spec.id == "stable" {
        format!(
            "https://static.rust-lang.org/dist/channel-rust-{}.toml",
            spec.compiler_version
        )
    } else {
        "https://static.rust-lang.org/dist/2026-11-30/channel-rust-nightly.toml".to_owned()
    };
    let manifest_source = toolchain_manifest_source(spec, &host_locks, &targets);
    responses.insert(manifest_url.clone(), manifest_source.clone());
    ToolchainLock {
        version: spec.version.to_owned(),
        compiler_version: spec.compiler_version.to_owned(),
        manifest: LockedComponent {
            url: manifest_url,
            sha256: digest(&manifest_source),
        },
        hosts: host_locks,
        targets,
    }
}

fn toolchain_manifest_source(
    spec: &ToolchainLockSpec<'_>,
    hosts: &BTreeMap<String, ToolchainHostLock>,
    targets: &BTreeMap<String, ToolchainHostLock>,
) -> Vec<u8> {
    let mut source = format!(
        "manifest-version = \"2\"\ndate = \"2026-11-30\"\n\n[pkg.rustc]\nversion = \"{} (fixture)\"\n\n[pkg.rust]\n",
        spec.compiler_version
    );
    for (host, host_lock) in hosts {
        source.push_str(&format!("\n[pkg.rust.target.{host}]\navailable = true\n"));
        let components = ["cargo", "rustc", "rust-std"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        source.push_str(&format!(
            "components = [{}]\n",
            component_references(&components, host)
        ));
        let extensions = host_lock
            .components
            .keys()
            .filter(|name| !["cargo", "rustc", "rust-std"].contains(&name.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        source.push_str(&format!(
            "extensions = [{}]\n",
            component_references(&extensions, host)
        ));
    }
    for host_lock in hosts.values() {
        for (name, component) in &host_lock.components {
            append_package_target(
                &mut source,
                dist_package(name),
                &component.url,
                &component.sha256.to_string(),
            );
        }
    }
    for host_lock in targets.values() {
        for (name, component) in &host_lock.components {
            append_package_target(
                &mut source,
                name,
                &component.url,
                &component.sha256.to_string(),
            );
        }
    }
    source.into_bytes()
}

fn component_references(components: &[String], host: &str) -> String {
    components
        .iter()
        .map(|name| {
            let package = dist_package(name);
            let target = if package == "rust-src" { "*" } else { host };
            format!("{{ pkg = \"{package}\", target = \"{target}\" }}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn append_package_target(source: &mut String, package: &str, url: &str, hash: &str) {
    let target = url
        .split('/')
        .next_back()
        .and_then(|filename| filename.strip_suffix(".tar.xz"))
        .and_then(|stem| stem.strip_prefix(&format!("{package}-")))
        .unwrap_or("*");
    let target = if package == "rust-src" { "*" } else { target };
    source.push_str(&format!(
        "\n[pkg.{package}.target.\"{target}\"]\navailable = true\nxz_url = \"{url}\"\nxz_hash = \"{hash}\"\n"
    ));
}

fn dist_package(name: &str) -> &str {
    match name {
        "clippy" => "clippy-preview",
        "miri" => "miri-preview",
        "rustfmt" => "rustfmt-preview",
        name => name,
    }
}

struct ArchiveContents<'a> {
    path: &'a str,
    content: Vec<u8>,
}

fn cargo_edit_archive() -> Vec<u8> {
    let files = [
        ArchiveContents {
            path: "bin/cargo-add",
            content: executable("cargo-add", "cargo-edit 0.13.14"),
        },
        ArchiveContents {
            path: "bin/cargo-rm",
            content: executable("cargo-rm", "cargo-edit 0.13.14"),
        },
        ArchiveContents {
            path: "bin/cargo-upgrade",
            content: executable("cargo-upgrade", "cargo-edit 0.13.14"),
        },
    ];
    tar_gz(&files)
}

fn single_binary_archive(name: &str, output: &str) -> Vec<u8> {
    let path = format!("bin/{name}");
    let file = ArchiveContents {
        path: &path,
        content: executable(name, output),
    };
    tar_gz(&[file])
}

fn tar_gz(files: &[ArchiveContents<'_>]) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut archive = Builder::new(encoder);
    for file in files {
        let mut header = Header::new_gnu();
        header.set_size(file.content.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(&mut header, file.path, Cursor::new(&file.content))
            .expect("archive file appends");
    }
    archive
        .into_inner()
        .expect("tar archive closes")
        .finish()
        .expect("gzip archive closes")
}

fn rustup_archive() -> Vec<u8> {
    b"fixture rustup-init".to_vec()
}

fn executable(name: &str, output: &str) -> Vec<u8> {
    let body = if name == "cargo" {
        "#!/bin/sh\nset -eu\ncase \"${1-}\" in\n  upgrade) shift; if [ -x \"${CARGO_HOME}/bin/cargo-upgrade\" ]; then exec \"${CARGO_HOME}/bin/cargo-upgrade\" \"$@\"; fi; exec cargo-upgrade \"$@\" ;;\n  bloat) shift; if [ -x \"${CARGO_HOME}/bin/cargo-bloat\" ]; then exec \"${CARGO_HOME}/bin/cargo-bloat\" \"$@\"; fi; exec cargo-bloat \"$@\" ;;\n  miri) shift; exec cargo-miri \"$@\" ;;\n  *) printf '%s\\n' 'cargo 1.80.0' ;;\nesac\n".to_owned()
    } else if name == "rustc" {
        "#!/bin/sh\nset -eu\ntoolchain=$(basename \"$(dirname \"$(dirname \"$(dirname \"$0\")\")\")\")\ncase \"${1-}\" in\n  --version) case \"$toolchain\" in stable) printf '%s\\n' 'rustc 1.80.0';; nightly) printf '%s\\n' 'rustc 1.81.0-nightly';; esac ;;\n  --print) target=${4-}; printf '%s\\n' \"$(dirname \"$0\")/../lib/rustlib/$target/lib\" ;;\n  *) exit 2 ;;\nesac\n".to_owned()
    } else if name == "cargo-miri" || name == "miri" {
        format!(
            "#!/bin/sh\ntoolchain=$(basename \"$(dirname \"$(dirname \"$(dirname \"$0\")\")\")\")\nprintf '%s-%s\\n' '{name}' \"$toolchain\"\n"
        )
    } else {
        format!("#!/bin/sh\nprintf '%s\\n' '{output}'\n")
    };
    body.into_bytes()
}

fn locked_component(url: String, bytes: &[u8]) -> LockedComponent {
    LockedComponent {
        url,
        sha256: digest(bytes),
    }
}

fn digest(bytes: &[u8]) -> Sha256Digest {
    Sha256Digest::new(encode(Sha256::digest(bytes))).expect("SHA-256 is valid")
}

fn version(value: &str) -> SemverVersion {
    SemverVersion::from_str(value).expect("semantic version parses")
}

fn command(value: &str) -> CommandId {
    CommandId::from_str(value).expect("command parses")
}

fn archive_path(value: &str) -> ArchivePath {
    ArchivePath::new(value).expect("archive path parses")
}

fn tool_id(value: &str) -> ToolId {
    ToolId::from_str(value).expect("tool ID parses")
}

fn toolchain_id(value: &str) -> ToolchainId {
    ToolchainId::from_str(value).expect("toolchain ID parses")
}
