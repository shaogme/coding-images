#[cfg(all(test, unix))]
use {
    crate::filesystem::OsInstallFileSystem,
    std::{fs::create_dir, os::unix::fs::symlink},
    tempfile::tempdir,
};

use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

use hex::encode;
use rust_tool_config::{Config, ToolchainComponent as ConfigComponent, ToolchainTrack};
use rust_tool_lock::{LockedComponent, ToolchainHostLock, ToolchainLock};
use rust_tool_model::{ProfilePlan, Sha256Digest, ToolchainComponent, ToolchainId};
use rust_tool_net::HttpClient;
use rust_tool_rust_dist::{ComponentArtifact, LockedDistArtifact, RustDistManifest};
use serde::{Deserialize, Serialize};
use serde_json::{from_slice, to_vec_pretty};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{InstallerError, download::ArtifactDownloader, filesystem::InstallFileSystem};

const MANIFEST_RECEIPT_DIRECTORY: &str = ".rust-tool/manifests";

pub(crate) struct DistributionRequest<'a> {
    pub(crate) id: &'a ToolchainId,
    pub(crate) config: &'a Config,
    pub(crate) lock: &'a ToolchainLock,
    pub(crate) plan: &'a ProfilePlan,
    pub(crate) scratch_root: &'a Path,
    pub(crate) rustup_home: &'a Path,
}

pub(crate) struct PreparedDistribution {
    server_url: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RustDistManifestReceipt {
    toolchain_id: String,
    manifest_url: String,
    manifest_sha256: Sha256Digest,
    effective_manifest_sha256: Sha256Digest,
    compiler_version: String,
    date: String,
}

pub(crate) struct RustupDistributionMirror;

impl PreparedDistribution {
    pub(crate) fn server_url(&self) -> &str {
        &self.server_url
    }
}

impl RustupDistributionMirror {
    pub(crate) async fn prepare<F>(
        filesystem: &F,
        client: &HttpClient,
        request: &DistributionRequest<'_>,
        channel: &str,
    ) -> Result<PreparedDistribution, InstallerError>
    where
        F: InstallFileSystem,
    {
        let lock = request.lock;
        let host_lock = Self::host_lock(request, lock)?;
        Self::validate_required_urls(request, lock, host_lock)?;

        let mirror_root = request
            .scratch_root
            .join(format!("rustup-dist-{}", request.id));
        if filesystem.path_exists(&mirror_root)? {
            return Err(Self::verification(
                "Rustup distribution mirror",
                "the isolated mirror staging path already exists".to_owned(),
            ));
        }
        Self::create_safe_directory_tree(filesystem, request.scratch_root, &mirror_root)?;

        let immutable_path = request
            .scratch_root
            .join(format!("immutable-{}.toml", request.id));
        let downloader = ArtifactDownloader::new(client, filesystem);
        downloader
            .fetch(&lock.manifest.url, &lock.manifest.sha256, &immutable_path)
            .await?;
        let immutable_bytes = Self::read_file(filesystem, &immutable_path)?;
        let immutable_text = String::from_utf8(immutable_bytes.clone())
            .map_err(|error| Self::verification("Rust distribution manifest", error.to_string()))?;
        let manifest = RustDistManifest::from_toml(&immutable_text)
            .map_err(|error| Self::verification("Rust distribution manifest", error.to_string()))?;
        let locked_artifacts = Self::locked_artifacts(&manifest, request, lock)?;
        let effective_text = manifest
            .effective_toml(&request.plan.host.to_string(), &locked_artifacts)
            .map_err(|error| {
                Self::verification("effective Rust distribution manifest", error.to_string())
            })?;
        RustDistManifest::from_toml(&effective_text).map_err(|error| {
            Self::verification("effective Rust distribution manifest", error.to_string())
        })?;
        let mut archives = BTreeMap::new();
        for artifact in &locked_artifacts {
            let path = Self::path_for_url(artifact.url())?;
            if let Some(previous) = archives.insert(path.clone(), artifact)
                && previous.sha256() != artifact.sha256()
            {
                return Err(Self::verification(
                    "Rust distribution mirror",
                    format!(
                        "archive URL `{}` has conflicting lock hashes",
                        artifact.url()
                    ),
                ));
            }
        }
        for (relative_path, artifact) in archives {
            let destination = mirror_root.join(relative_path);
            Self::prepare_parent(filesystem, &mirror_root, &destination)?;
            downloader
                .fetch(artifact.url(), artifact.sha256(), &destination)
                .await?;
        }

        let channel_manifest_name = format!("channel-rust-{channel}.toml");
        let channel_manifest_path = mirror_root.join("dist").join(&channel_manifest_name);
        Self::prepare_parent(filesystem, &mirror_root, &channel_manifest_path)?;
        Self::write_new_file(
            filesystem,
            &channel_manifest_path,
            effective_text.as_bytes(),
        )?;
        let effective_hash = Self::digest(effective_text.as_bytes())?;
        let checksum_path = mirror_root
            .join("dist")
            .join(format!("{channel_manifest_name}.sha256"));
        Self::prepare_parent(filesystem, &mirror_root, &checksum_path)?;
        let checksum_file = format!("{}  {channel_manifest_name}\n", effective_hash);
        Self::write_new_file(filesystem, &checksum_path, checksum_file.as_bytes())?;

        let receipt = RustDistManifestReceipt {
            toolchain_id: request.id.to_string(),
            manifest_url: lock.manifest.url.clone(),
            manifest_sha256: lock.manifest.sha256.clone(),
            effective_manifest_sha256: effective_hash,
            compiler_version: manifest.compiler_version().to_owned(),
            date: manifest.date().to_owned(),
        };
        Self::persist_receipt(
            filesystem,
            request,
            &immutable_path,
            &channel_manifest_path,
            &receipt,
        )?;
        let server_url = Url::from_directory_path(&mirror_root)
            .map_err(|()| {
                Self::verification(
                    "Rustup distribution mirror",
                    "mirror path cannot be represented as a file URL".to_owned(),
                )
            })?
            .to_string()
            .trim_end_matches('/')
            .to_owned();
        Ok(PreparedDistribution { server_url })
    }

    pub(crate) fn verify_receipt<F>(
        filesystem: &F,
        request: &DistributionRequest<'_>,
        host_toolchain: &str,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        let lock = request.lock;
        let receipt_root = Self::receipt_root(request.rustup_home, request.id);
        let immutable_path = receipt_root.join("immutable.toml");
        let effective_path = receipt_root.join("effective.toml");
        let receipt_path = receipt_root.join("receipt.json");
        for path in [&immutable_path, &effective_path, &receipt_path] {
            Self::ensure_safe_existing_path(filesystem, request.rustup_home, path)?;
        }
        let receipt_bytes = Self::read_file(filesystem, &receipt_path)?;
        let receipt: RustDistManifestReceipt = from_slice(&receipt_bytes).map_err(|error| {
            Self::verification("Rust distribution manifest receipt", error.to_string())
        })?;
        if receipt.toolchain_id != request.id.as_str()
            || receipt.manifest_url != lock.manifest.url
            || receipt.manifest_sha256 != lock.manifest.sha256
        {
            return Err(Self::verification(
                "Rust distribution manifest receipt",
                "receipt identity or immutable manifest lock entry does not match".to_owned(),
            ));
        }
        let immutable_bytes = Self::read_file(filesystem, &immutable_path)?;
        if Self::digest(&immutable_bytes)? != lock.manifest.sha256 {
            return Err(Self::verification(
                "immutable Rust distribution manifest",
                "receipt bytes do not match the locked SHA-256".to_owned(),
            ));
        }
        let immutable_text = String::from_utf8(immutable_bytes).map_err(|error| {
            Self::verification("immutable Rust distribution manifest", error.to_string())
        })?;
        let manifest = RustDistManifest::from_toml(&immutable_text).map_err(|error| {
            Self::verification("immutable Rust distribution manifest", error.to_string())
        })?;
        let configured = request.config.toolchains().get(request.id).ok_or_else(|| {
            Self::verification(
                "Rust distribution manifest",
                "configured toolchain is missing".to_owned(),
            )
        })?;
        let locked_artifacts = Self::locked_artifacts(&manifest, request, lock)?;
        let expected_effective = manifest
            .effective_toml(&request.plan.host.to_string(), &locked_artifacts)
            .map_err(|error| {
                Self::verification("effective Rust distribution manifest", error.to_string())
            })?;
        let effective_bytes = Self::read_file(filesystem, &effective_path)?;
        if Self::digest(&effective_bytes)? != receipt.effective_manifest_sha256 {
            return Err(Self::verification(
                "effective Rust distribution manifest",
                "receipt bytes do not match the recorded SHA-256".to_owned(),
            ));
        }
        let effective_text = String::from_utf8(effective_bytes).map_err(|error| {
            Self::verification("effective Rust distribution manifest", error.to_string())
        })?;
        let expected_effective =
            RustDistManifest::from_toml(&expected_effective).map_err(|error| {
                Self::verification("effective Rust distribution manifest", error.to_string())
            })?;
        let effective = RustDistManifest::from_toml(&effective_text).map_err(|error| {
            Self::verification("effective Rust distribution manifest", error.to_string())
        })?;
        if !manifest_matches_lock(&manifest, configured.track(), lock)
            || receipt.compiler_version != lock.compiler_version
            || receipt.date != manifest.date()
            || !effective.semantically_matches(&expected_effective)
        {
            return Err(Self::verification(
                "Rust distribution manifest receipt",
                "immutable manifest, receipt, and lock do not agree".to_owned(),
            ));
        }
        let installed_path = request
            .rustup_home
            .join("toolchains")
            .join(host_toolchain)
            .join("lib/rustlib/multirust-channel-manifest.toml");
        Self::ensure_safe_existing_path(filesystem, request.rustup_home, &installed_path)?;
        let installed_bytes = Self::read_file(filesystem, &installed_path)?;
        let installed_text = String::from_utf8(installed_bytes)
            .map_err(|error| Self::verification("Rustup installed manifest", error.to_string()))?;
        let installed = RustDistManifest::from_toml(&installed_text)
            .map_err(|error| Self::verification("Rustup installed manifest", error.to_string()))?;
        if !installed.semantically_matches(&effective) {
            return Err(Self::verification(
                "Rustup installed manifest",
                "installed manifest differs from the effective locked manifest".to_owned(),
            ));
        }
        Ok(())
    }

    fn locked_artifacts(
        manifest: &RustDistManifest,
        request: &DistributionRequest<'_>,
        lock: &ToolchainLock,
    ) -> Result<Vec<LockedDistArtifact>, InstallerError> {
        let configured = request.config.toolchains().get(request.id).ok_or_else(|| {
            Self::verification(
                "Rust distribution manifest",
                "configured toolchain is missing".to_owned(),
            )
        })?;
        let extensions = configured
            .components()
            .iter()
            .copied()
            .map(Self::distribution_component)
            .collect::<Vec<_>>();
        let plan = manifest
            .resolve_for(&request.plan.host, &extensions, &request.plan.rust_targets)
            .map_err(|error| Self::verification("Rust distribution manifest", error.to_string()))?;
        if plan.compiler_version() != lock.compiler_version {
            return Err(Self::verification(
                "Rust distribution manifest",
                format!(
                    "expected compiler {}, found {}",
                    lock.compiler_version,
                    plan.compiler_version()
                ),
            ));
        }
        match configured.track() {
            ToolchainTrack::Stable if lock.version != lock.compiler_version => {
                return Err(Self::verification(
                    "Rust distribution manifest",
                    "stable lock version differs from compiler version".to_owned(),
                ));
            }
            ToolchainTrack::Nightly
                if lock.version != format!("nightly-{}", plan.manifest_date()) =>
            {
                return Err(Self::verification(
                    "Rust distribution manifest",
                    "nightly lock date differs from immutable manifest".to_owned(),
                ));
            }
            _ => {}
        }
        let host_lock = Self::host_lock(request, lock)?;
        let mut artifacts = Vec::new();
        for artifact in plan.host_components() {
            let key = Self::lock_component_name(artifact.package());
            let locked = host_lock.components.get(&key).ok_or_else(|| {
                Self::verification(
                    "Rust distribution manifest",
                    format!("lock is missing host component `{key}`"),
                )
            })?;
            artifacts.push(Self::match_artifact(artifact, locked)?);
        }
        if artifacts.len() != host_lock.components.len() {
            return Err(Self::verification(
                "Rust distribution manifest",
                "lock has host components not declared by the immutable manifest".to_owned(),
            ));
        }
        for group in plan.target_components() {
            let target = group.target().to_string();
            let target_lock = lock.targets.get(&target).ok_or_else(|| {
                Self::verification(
                    "Rust distribution manifest",
                    format!("lock is missing target `{target}`"),
                )
            })?;
            for artifact in group.components() {
                let locked = target_lock
                    .components
                    .get(artifact.package())
                    .ok_or_else(|| {
                        Self::verification(
                            "Rust distribution manifest",
                            format!(
                                "lock is missing target component `{}` for `{target}`",
                                artifact.package()
                            ),
                        )
                    })?;
                artifacts.push(Self::match_artifact(artifact, locked)?);
            }
        }
        Ok(artifacts)
    }

    fn match_artifact(
        artifact: &ComponentArtifact,
        locked: &LockedComponent,
    ) -> Result<LockedDistArtifact, InstallerError> {
        if artifact.url() != locked.url || artifact.sha256() != &locked.sha256 {
            return Err(Self::verification(
                "Rust distribution manifest",
                format!(
                    "locked component `{}` for `{}` differs from immutable manifest",
                    artifact.package(),
                    artifact.target()
                ),
            ));
        }
        Ok(LockedDistArtifact::new(
            artifact.package(),
            artifact.target(),
            locked.url.clone(),
            locked.sha256.clone(),
        ))
    }

    fn validate_required_urls(
        request: &DistributionRequest<'_>,
        lock: &ToolchainLock,
        host_lock: &ToolchainHostLock,
    ) -> Result<(), InstallerError> {
        Self::path_for_url(&lock.manifest.url)?;
        for component in host_lock.components.values() {
            Self::path_for_url(&component.url)?;
        }
        for target in &request.plan.rust_targets {
            let name = target.to_string();
            let target_lock =
                lock.targets
                    .get(&name)
                    .ok_or_else(|| InstallerError::MissingToolchainTarget {
                        toolchain: request.id.to_string(),
                        target: name.clone(),
                    })?;
            for component in target_lock.components.values() {
                Self::path_for_url(&component.url)?;
            }
        }
        Ok(())
    }

    fn host_lock<'a>(
        request: &DistributionRequest<'_>,
        lock: &'a ToolchainLock,
    ) -> Result<&'a ToolchainHostLock, InstallerError> {
        lock.hosts
            .get(&request.plan.host.to_string())
            .ok_or_else(|| InstallerError::MissingToolchainHost {
                toolchain: request.id.to_string(),
                host: request.plan.host.to_string(),
            })
    }

    fn distribution_component(component: ConfigComponent) -> ToolchainComponent {
        match component {
            ConfigComponent::Clippy => ToolchainComponent::Clippy,
            ConfigComponent::Miri => ToolchainComponent::Miri,
            ConfigComponent::RustSrc => ToolchainComponent::RustSrc,
            ConfigComponent::Rustfmt => ToolchainComponent::Rustfmt,
        }
    }

    fn lock_component_name(package: &str) -> String {
        match package {
            "clippy-preview" => "clippy".to_owned(),
            "miri-preview" => "miri".to_owned(),
            "rustfmt-preview" => "rustfmt".to_owned(),
            _ => package.to_owned(),
        }
    }

    fn path_for_url(url: &str) -> Result<PathBuf, InstallerError> {
        let invalid = || {
            Self::verification(
                "Rust distribution URL",
                format!("unsafe or non-official lock URL `{url}`"),
            )
        };
        if !url.starts_with("https://static.rust-lang.org/dist/")
            || url.bytes().any(|byte| {
                byte.is_ascii_whitespace()
                    || byte.is_ascii_control()
                    || matches!(byte, b'%' | b'\\' | b'?' | b'#' | b'@')
            })
        {
            return Err(invalid());
        }
        let parsed = Url::parse(url).map_err(|_| invalid())?;
        if parsed.as_str() != url
            || parsed.scheme() != "https"
            || parsed.host_str() != Some("static.rust-lang.org")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(invalid());
        }
        let relative = url
            .strip_prefix("https://static.rust-lang.org/")
            .ok_or_else(invalid)?;
        let segments = relative.split('/').collect::<Vec<_>>();
        if segments.len() < 2
            || segments[0] != "dist"
            || segments.iter().any(|segment| {
                segment.is_empty()
                    || *segment == "."
                    || *segment == ".."
                    || !segment.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
            })
        {
            return Err(invalid());
        }
        let mut path = PathBuf::new();
        for segment in segments {
            path.push(segment);
        }
        if path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(invalid());
        }
        Ok(path)
    }

    fn prepare_parent<F>(
        filesystem: &F,
        root: &Path,
        destination: &Path,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        let parent = destination.parent().ok_or_else(|| {
            Self::verification(
                "Rustup distribution mirror",
                "file has no parent directory".to_owned(),
            )
        })?;
        Self::create_safe_directory_tree(filesystem, root, parent)?;
        if filesystem.path_exists(destination)? {
            return Err(Self::verification(
                "Rustup distribution mirror",
                format!(
                    "refusing to replace pre-existing mirror path `{}`",
                    destination.display()
                ),
            ));
        }
        Ok(())
    }

    fn create_safe_directory_tree<F>(
        filesystem: &F,
        root: &Path,
        directory: &Path,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        let relative = directory.strip_prefix(root).map_err(|_| {
            Self::verification(
                "Rustup distribution mirror",
                "directory escapes its staging root".to_owned(),
            )
        })?;
        let mut current = root.to_path_buf();
        Self::ensure_not_symlink(filesystem, &current)?;
        if !filesystem.directory_exists(&current)? {
            return Err(Self::verification(
                "Rustup distribution mirror",
                format!("staging directory `{}` is missing", current.display()),
            ));
        }
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(Self::verification(
                    "Rustup distribution mirror",
                    "unsafe directory component".to_owned(),
                ));
            };
            current.push(name);
            if filesystem.path_exists(&current)? {
                Self::ensure_not_symlink(filesystem, &current)?;
                if !filesystem.directory_exists(&current)? {
                    return Err(Self::verification(
                        "Rustup distribution mirror",
                        format!("staging path `{}` is not a directory", current.display()),
                    ));
                }
            } else {
                filesystem.create_directory(&current)?;
                Self::ensure_not_symlink(filesystem, &current)?;
            }
        }
        Ok(())
    }

    fn ensure_not_symlink<F>(filesystem: &F, path: &Path) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        if filesystem.is_symlink(path)? {
            return Err(Self::verification(
                "Rustup distribution mirror",
                format!("staging path `{}` is a symbolic link", path.display()),
            ));
        }
        Ok(())
    }

    fn ensure_safe_existing_path<F>(
        filesystem: &F,
        root: &Path,
        path: &Path,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        let relative = path.strip_prefix(root).map_err(|_| {
            Self::verification(
                "Rust distribution manifest receipt",
                "receipt path escapes Rustup home".to_owned(),
            )
        })?;
        let mut current = root.to_path_buf();
        Self::ensure_not_symlink(filesystem, &current)?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(Self::verification(
                    "Rust distribution manifest receipt",
                    "unsafe receipt path".to_owned(),
                ));
            };
            current.push(name);
            Self::ensure_not_symlink(filesystem, &current)?;
        }
        Ok(())
    }

    fn persist_receipt<F>(
        filesystem: &F,
        request: &DistributionRequest<'_>,
        immutable_source: &Path,
        effective_source: &Path,
        receipt: &RustDistManifestReceipt,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        let root = Self::receipt_root(request.rustup_home, request.id);
        Self::create_safe_directory_tree(filesystem, request.rustup_home, &root)?;
        let immutable_path = root.join("immutable.toml");
        let effective_path = root.join("effective.toml");
        let receipt_path = root.join("receipt.json");
        Self::ensure_safe_existing_path(filesystem, request.rustup_home, &immutable_path)?;
        Self::ensure_safe_existing_path(filesystem, request.rustup_home, &effective_path)?;
        Self::ensure_safe_existing_path(filesystem, request.rustup_home, &receipt_path)?;
        filesystem.copy_file(immutable_source, &immutable_path)?;
        filesystem.copy_file(effective_source, &effective_path)?;
        let serialized = to_vec_pretty(receipt).map_err(|error| {
            Self::verification("Rust distribution manifest receipt", error.to_string())
        })?;
        Self::write_new_file(filesystem, &receipt_path, &serialized)
    }

    fn receipt_root(rustup_home: &Path, id: &ToolchainId) -> PathBuf {
        rustup_home
            .join(MANIFEST_RECEIPT_DIRECTORY)
            .join(id.as_str())
    }

    fn write_new_file<F>(filesystem: &F, path: &Path, bytes: &[u8]) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        if filesystem.path_exists(path)? {
            return Err(Self::verification(
                "Rust distribution mirror",
                format!("refusing to replace existing file `{}`", path.display()),
            ));
        }
        let mut file = filesystem.create_file(path)?;
        file.write_all(bytes)
            .map_err(|error| InstallerError::io(path, error))?;
        filesystem.sync_file(&mut file, path)
    }

    fn read_file<F>(filesystem: &F, path: &Path) -> Result<Vec<u8>, InstallerError>
    where
        F: InstallFileSystem,
    {
        let mut file = filesystem.open_file(path)?;
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)
            .map_err(|error| InstallerError::io(path, error))?;
        Ok(contents)
    }

    fn digest(bytes: &[u8]) -> Result<Sha256Digest, InstallerError> {
        Sha256Digest::new(encode(Sha256::digest(bytes)))
            .map_err(|error| Self::verification("Rust distribution manifest", error.to_string()))
    }

    fn verification(command: &str, message: String) -> InstallerError {
        InstallerError::Verification {
            command: command.to_owned(),
            message,
        }
    }
}

fn manifest_matches_lock(
    manifest: &RustDistManifest,
    track: ToolchainTrack,
    lock: &ToolchainLock,
) -> bool {
    if manifest.compiler_version() != lock.compiler_version {
        return false;
    }
    match track {
        ToolchainTrack::Stable => lock.version == manifest.compiler_version(),
        ToolchainTrack::Nightly => lock.version == format!("nightly-{}", manifest.date()),
    }
}

#[cfg(all(test, unix))]
#[test]
fn directory_creation_rejects_symlinks_before_writing_through_them() {
    let sandbox = tempdir().expect("create temporary test directory");
    let root = sandbox.path().join("staging");
    let outside = sandbox.path().join("outside");
    create_dir(&root).expect("create staging root");
    create_dir(&outside).expect("create outside directory");
    symlink(&outside, root.join("linked")).expect("create symbolic link");
    let filesystem = OsInstallFileSystem;

    let error = RustupDistributionMirror::create_safe_directory_tree(
        &filesystem,
        &root,
        &root.join("linked/escaped"),
    )
    .expect_err("directory creation through a symbolic link must fail");

    assert!(error.to_string().contains("symbolic link"));
    assert!(!outside.join("escaped").exists());
}
