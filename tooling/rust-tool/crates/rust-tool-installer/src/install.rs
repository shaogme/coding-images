use std::{
    collections::BTreeSet,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    str::FromStr,
    sync::Arc,
};

use hex::encode;
use rust_tool_config::{Config, ToolConfig, ToolKind};
use rust_tool_lock::{Lockfile, ToolArtifactLock, ToolLock};
use rust_tool_model::{ArchiveFormat, ArtifactTriple, CommandId, ProfileId, ProfilePlan, ToolId};
use rust_tool_net::HttpClient;
use sha2::{Digest, Sha256};

use crate::{
    InstallerError, OsInstallFileSystem, ProcessCommandRunner,
    archive::{ArchiveExtractor, ArchiveRequest},
    command::CommandRunner,
    download::ArtifactDownloader,
    filesystem::InstallFileSystem,
    publication::{ProfilePublisher, PublicationRequest},
    toolchain::{RustupInstallRequest, RustupProxyGenerator, ToolchainInstaller},
    verify::{VerificationRequest, Verifier},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallOptions {
    prefix: PathBuf,
    rustup_home: PathBuf,
}

impl InstallOptions {
    pub fn new(prefix: impl Into<PathBuf>) -> Self {
        Self {
            prefix: prefix.into(),
            rustup_home: PathBuf::from("/data/rustup"),
        }
    }

    pub fn with_rustup_home(mut self, rustup_home: impl Into<PathBuf>) -> Self {
        self.rustup_home = rustup_home.into();
        self
    }

    pub fn prefix(&self) -> &Path {
        &self.prefix
    }

    pub fn rustup_home(&self) -> &Path {
        &self.rustup_home
    }

    pub(crate) fn validate_paths(&self) -> Result<(), InstallerError> {
        if !self.prefix.is_absolute() {
            return Err(InstallerError::InvalidPrefix {
                prefix: self.prefix.clone(),
            });
        }
        if !self.rustup_home.is_absolute() {
            return Err(InstallerError::InvalidPrefix {
                prefix: self.rustup_home.clone(),
            });
        }
        let normalized_home = Self::normalize_absolute_path(&self.rustup_home);
        if normalized_home == Path::new("/") {
            return Err(InstallerError::UnsafeRustupHome {
                path: self.rustup_home.clone(),
                reason: "the filesystem root cannot be used as Rustup home".to_owned(),
            });
        }
        let resolved_prefix = Self::resolve_path(&Self::normalize_absolute_path(&self.prefix))?;
        let resolved_home = Self::resolve_path(&normalized_home)?;
        if resolved_home == Path::new("/") {
            return Err(InstallerError::UnsafeRustupHome {
                path: self.rustup_home.clone(),
                reason: "the resolved filesystem root cannot be used as Rustup home".to_owned(),
            });
        }
        if resolved_home.starts_with(&resolved_prefix)
            || resolved_prefix.starts_with(&resolved_home)
        {
            return Err(InstallerError::UnsafeRustupHome {
                path: self.rustup_home.clone(),
                reason: format!(
                    "Rustup home must not overlap installation prefix `{}`",
                    self.prefix.display()
                ),
            });
        }
        Ok(())
    }

    fn normalize_absolute_path(path: &Path) -> PathBuf {
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                Component::RootDir | Component::Prefix(_) => {
                    normalized.push(component.as_os_str());
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    normalized.pop();
                }
                Component::Normal(name) => normalized.push(name),
            }
        }
        normalized
    }

    fn resolve_path(path: &Path) -> Result<PathBuf, InstallerError> {
        let mut ancestor = path;
        let mut suffix = PathBuf::new();
        loop {
            match fs::canonicalize(ancestor) {
                Ok(mut resolved) => {
                    resolved.push(suffix);
                    return Ok(resolved);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    match fs::symlink_metadata(ancestor) {
                        Err(metadata_error) if metadata_error.kind() == ErrorKind::NotFound => {}
                        Err(metadata_error) => {
                            return Err(InstallerError::io(ancestor, metadata_error));
                        }
                        Ok(_) => return Err(InstallerError::io(ancestor, error)),
                    }
                    let Some(name) = ancestor.file_name() else {
                        return Err(InstallerError::io(ancestor, error));
                    };
                    suffix = PathBuf::from(name).join(suffix);
                    let Some(parent) = ancestor.parent() else {
                        return Err(InstallerError::io(ancestor, error));
                    };
                    ancestor = parent;
                }
                Err(error) => return Err(InstallerError::io(ancestor, error)),
            }
        }
    }
}

pub struct Installer<F = OsInstallFileSystem, R = ProcessCommandRunner> {
    client: HttpClient,
    filesystem: Arc<F>,
    runner: R,
}

struct ToolInstallRequest<'a> {
    profile: &'a ProfileId,
    tool_id: &'a ToolId,
    tool_config: &'a ToolConfig,
    tool_lock: &'a ToolLock,
    artifact_target: &'a ArtifactTriple,
    release_root: &'a Path,
    working_root: &'a Path,
}

impl Installer<OsInstallFileSystem, ProcessCommandRunner> {
    pub fn new(client: HttpClient) -> Self {
        Self {
            client,
            filesystem: Arc::new(OsInstallFileSystem),
            runner: ProcessCommandRunner,
        }
    }
}

impl<F, R> Installer<F, R>
where
    F: InstallFileSystem,
    R: CommandRunner,
{
    pub fn with_components(client: HttpClient, filesystem: F, runner: R) -> Self {
        Self {
            client,
            filesystem: Arc::new(filesystem),
            runner,
        }
    }

    pub async fn install(
        &self,
        config: &Config,
        lock: &Lockfile,
        plan: &ProfilePlan,
        options: &InstallOptions,
    ) -> Result<(), InstallerError> {
        lock.validate(config)?;
        Self::validate_plan(config, plan)?;
        options.validate_paths()?;
        let rustup_home_exists = self.filesystem.path_exists(&options.rustup_home)?;
        if rustup_home_exists
            && (self.filesystem.is_symlink(&options.rustup_home)?
                || !self.filesystem.directory_exists(&options.rustup_home)?)
        {
            return Err(InstallerError::ForeignCommandPath {
                path: options.rustup_home.clone(),
            });
        }
        let profile_root = Self::profile_root(options.prefix(), plan);
        let releases = profile_root.join("releases");
        self.filesystem.create_directory(&releases)?;
        let release_id = Self::release_id(lock, plan)?;
        let release_path = releases.join(&release_id);
        let command_set = Self::profile_commands(config, lock, plan)?;
        ProfilePublisher::preflight_aliases(
            self.filesystem.as_ref(),
            options.prefix(),
            &profile_root,
            &command_set,
        )?;
        let release_exists = self.filesystem.directory_exists(&release_path)?;
        if release_exists {
            self.filesystem.set_directory_accessible(&release_path)?;
            ProfilePublisher::<F>::ensure_release_commands(
                self.filesystem.as_ref(),
                &release_path,
                &command_set,
            )?;
        }

        let staging_path = self
            .filesystem
            .create_temporary_directory(&releases, ".rust-tool-stage-")?;
        let mut stage_guard = StagingGuard::new(self.filesystem.as_ref(), staging_path.clone());
        let working = staging_path.join(".work");
        self.filesystem.create_directory(&working)?;
        let downloader = ArtifactDownloader::new(&self.client, self.filesystem.as_ref());
        if !release_exists {
            let mut installed_commands = BTreeSet::new();
            for tool_id in &plan.tools {
                let Some(tool_config) = config.tools().get(tool_id) else {
                    return Err(InstallerError::MissingArtifact {
                        profile: plan.profile.to_string(),
                        target: plan.host.to_string(),
                    });
                };
                let Some(tool_lock) = lock.tools().get(tool_id) else {
                    return Err(InstallerError::MissingArtifact {
                        profile: plan.profile.to_string(),
                        target: plan.host.to_string(),
                    });
                };
                let target = plan.host.artifact_triple(tool_config.artifact_libc())?;
                let request = ToolInstallRequest {
                    profile: &plan.profile,
                    tool_id,
                    tool_config,
                    tool_lock,
                    artifact_target: &target,
                    release_root: &staging_path,
                    working_root: &working,
                };
                for command in
                    ToolInstaller::install(&self.filesystem, &downloader, &request).await?
                {
                    if !installed_commands.insert(command.clone()) {
                        return Err(InstallerError::CommandCollision {
                            command: command.to_string(),
                        });
                    }
                }
            }
        }

        if !rustup_home_exists {
            self.filesystem.create_directory(&options.rustup_home)?;
        }
        let mut rustup_home_guard = CreatedDirectoryGuard::new(
            self.filesystem.as_ref(),
            options.rustup_home.clone(),
            !rustup_home_exists,
        );
        let rustup_home_stage = self
            .filesystem
            .create_temporary_directory(&options.rustup_home, ".rust-tool-rustup-stage-")?;
        let mut rustup_stage_guard =
            StagingGuard::new(self.filesystem.as_ref(), rustup_home_stage.clone());
        let cargo_home = working.join("cargo-home");
        self.filesystem.create_directory(&cargo_home)?;
        let rustup_init = if release_exists {
            None
        } else {
            Some(Self::rustup_init_path(config, lock, plan, &staging_path)?)
        };
        let rustup_request = RustupInstallRequest {
            config,
            lock,
            plan,
            host: &plan.host,
            rustup_home: &rustup_home_stage,
            cargo_home: &cargo_home,
            release_root: if release_exists {
                &release_path
            } else {
                &staging_path
            },
            scratch_root: &working,
            rustup_init: rustup_init.as_deref(),
        };
        ToolchainInstaller::install(
            &self.filesystem,
            &self.runner,
            &self.client,
            &rustup_request,
        )
        .await?;

        if !release_exists {
            self.filesystem.remove_directory(&working)?;
            ProfilePublisher::<F>::ensure_release_commands(
                self.filesystem.as_ref(),
                &staging_path,
                &command_set,
            )?;
            self.filesystem.rename(&staging_path, &release_path)?;
            stage_guard.commit();
        } else {
            self.filesystem.remove_directory(&staging_path)?;
            stage_guard.commit();
        }
        ProfilePublisher::publish(
            self.filesystem.as_ref(),
            &PublicationRequest {
                release: &release_path,
                profile_root: &profile_root,
                prefix: options.prefix(),
                release_id: &release_id,
                commands: &command_set,
                rustup_home_stage: &rustup_home_stage,
                rustup_home: options.rustup_home(),
            },
        )?;
        rustup_stage_guard.commit();
        rustup_home_guard.commit();
        Ok(())
    }

    pub async fn verify(
        &self,
        config: &Config,
        lock: &Lockfile,
        plan: &ProfilePlan,
        options: &InstallOptions,
    ) -> Result<(), InstallerError> {
        Verifier::verify(VerificationRequest {
            filesystem: self.filesystem.as_ref(),
            runner: &self.runner,
            config,
            lock,
            plan,
            options,
        })
        .await
    }

    fn validate_plan(config: &Config, plan: &ProfilePlan) -> Result<(), InstallerError> {
        let expected = config.profile_plan(&plan.profile, &plan.host)?;
        if expected != *plan {
            return Err(InstallerError::PlanMismatch {
                profile: plan.profile.to_string(),
                host: plan.host.to_string(),
            });
        }
        Ok(())
    }

    fn profile_commands(
        config: &Config,
        lock: &Lockfile,
        plan: &ProfilePlan,
    ) -> Result<BTreeSet<CommandId>, InstallerError> {
        let mut commands = RustupProxyGenerator::commands_for_profile(config, plan)?;
        for tool_id in &plan.tools {
            let Some(tool_config) = config.tools().get(tool_id) else {
                return Err(InstallerError::MissingArtifact {
                    profile: plan.profile.to_string(),
                    target: plan.host.to_string(),
                });
            };
            let target = plan.host.artifact_triple(tool_config.artifact_libc())?;
            let Some(tool_lock) = lock.tools().get(tool_id) else {
                return Err(InstallerError::MissingArtifact {
                    profile: plan.profile.to_string(),
                    target: target.to_string(),
                });
            };
            let Some(artifact) = tool_lock.artifacts.get(&target.to_string()) else {
                return Err(InstallerError::MissingArtifact {
                    profile: plan.profile.to_string(),
                    target: target.to_string(),
                });
            };
            for command in artifact.binaries.keys() {
                if !commands.insert(command.clone()) {
                    return Err(InstallerError::CommandCollision {
                        command: command.to_string(),
                    });
                }
            }
        }
        Ok(commands)
    }

    fn rustup_init_path(
        config: &Config,
        lock: &Lockfile,
        plan: &ProfilePlan,
        release_root: &Path,
    ) -> Result<PathBuf, InstallerError> {
        let (tool_id, tool_config) = config
            .tools()
            .iter()
            .find(|(_, tool)| tool.kind() == ToolKind::RustupDist)
            .ok_or_else(|| InstallerError::Verification {
                command: "rustup-init".to_owned(),
                message: "profile does not configure a locked Rustup bootstrap".to_owned(),
            })?;
        let target = plan.host.artifact_triple(tool_config.artifact_libc())?;
        let tool_lock =
            lock.tools()
                .get(tool_id)
                .ok_or_else(|| InstallerError::MissingArtifact {
                    profile: plan.profile.to_string(),
                    target: target.to_string(),
                })?;
        let artifact = tool_lock
            .artifacts
            .get(&target.to_string())
            .ok_or_else(|| InstallerError::MissingArtifact {
                profile: plan.profile.to_string(),
                target: target.to_string(),
            })?;
        let command =
            CommandId::from_str("rustup").map_err(|_| InstallerError::ReleaseIdentifier)?;
        let archive_path =
            artifact
                .binaries
                .get(&command)
                .ok_or_else(|| InstallerError::MissingArtifact {
                    profile: plan.profile.to_string(),
                    target: target.to_string(),
                })?;
        Ok(release_root
            .join("store/tools")
            .join(tool_id.as_str())
            .join(tool_lock.version.to_string())
            .join(target.to_string())
            .join(archive_path.as_str()))
    }

    fn profile_root(prefix: &Path, plan: &ProfilePlan) -> PathBuf {
        prefix
            .join("opt/rust-tools/profiles")
            .join(plan.profile.as_str())
            .join(plan.host.to_string())
    }

    fn release_id(lock: &Lockfile, plan: &ProfilePlan) -> Result<String, InstallerError> {
        let json = lock
            .to_json()
            .map_err(|_| InstallerError::ReleaseIdentifier)?;
        let mut digest = Sha256::new();
        digest.update(json.as_bytes());
        digest.update(plan.profile.as_str().as_bytes());
        digest.update(plan.host.to_string().as_bytes());
        Ok(encode(digest.finalize()))
    }
}

struct ToolInstaller;

impl ToolInstaller {
    async fn install<F>(
        filesystem: &Arc<F>,
        downloader: &ArtifactDownloader<'_, F>,
        request: &ToolInstallRequest<'_>,
    ) -> Result<BTreeSet<CommandId>, InstallerError>
    where
        F: InstallFileSystem,
    {
        let target_name = request.artifact_target.to_string();
        let Some(artifact) = request.tool_lock.artifacts.get(&target_name) else {
            return Err(InstallerError::MissingArtifact {
                profile: request.profile.to_string(),
                target: target_name,
            });
        };
        let binary_commands = Self::validate_binaries(request, artifact)?;
        let package_root = request
            .release_root
            .join("store/tools")
            .join(request.tool_id.as_str())
            .join(request.tool_lock.version.to_string())
            .join(&target_name);
        let archive_path = request
            .working_root
            .join("tools")
            .join(request.tool_id.as_str())
            .join(format!("artifact.{}", Self::extension(artifact.format)));
        if let Some(parent) = archive_path.parent() {
            filesystem.create_directory(parent)?;
        }
        downloader
            .fetch(&artifact.url, &artifact.sha256, &archive_path)
            .await?;
        let extraction = ArchiveRequest::binaries(
            &archive_path,
            &package_root,
            artifact.format,
            artifact.binaries.clone(),
        );
        let extracted = ArchiveExtractor::extract_blocking(
            Arc::clone(filesystem),
            extraction,
            artifact.url.clone(),
        )
        .await?;
        if request.tool_config.kind() == ToolKind::RustupDist {
            return Ok(BTreeSet::new());
        }
        let bin_directory = request.release_root.join("bin");
        filesystem.create_directory(&bin_directory)?;
        for command in &binary_commands {
            let binary =
                extracted
                    .binaries
                    .get(command)
                    .ok_or_else(|| InstallerError::MissingBinary {
                        archive: artifact.url.clone(),
                        command: command.to_string(),
                        path: artifact.binaries[command].to_string(),
                    })?;
            let relative_binary = binary.strip_prefix(request.release_root).map_err(|_| {
                InstallerError::UnsafeArchiveEntry {
                    path: binary.display().to_string(),
                    reason: "extracted binary is outside its release directory".to_owned(),
                }
            })?;
            let link_target = PathBuf::from("..").join(relative_binary);
            filesystem.create_symlink(&link_target, &bin_directory.join(command.as_str()))?;
        }
        Ok(binary_commands)
    }

    fn validate_binaries(
        request: &ToolInstallRequest<'_>,
        artifact: &ToolArtifactLock,
    ) -> Result<BTreeSet<CommandId>, InstallerError> {
        let configured = request
            .tool_config
            .commands()
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        let locked = artifact.binaries.keys().cloned().collect::<BTreeSet<_>>();
        if configured != locked {
            return Err(InstallerError::MissingArtifact {
                profile: request.profile.to_string(),
                target: request.artifact_target.to_string(),
            });
        }
        Ok(locked)
    }

    fn extension(format: ArchiveFormat) -> &'static str {
        match format {
            ArchiveFormat::Raw => "raw",
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::TarXz => "tar.xz",
            ArchiveFormat::Txz => "txz",
            ArchiveFormat::Zip => "zip",
        }
    }
}

struct StagingGuard<'a, F: InstallFileSystem> {
    filesystem: &'a F,
    path: PathBuf,
    committed: bool,
}

struct CreatedDirectoryGuard<'a, F: InstallFileSystem> {
    filesystem: &'a F,
    path: PathBuf,
    cleanup_when_empty: bool,
    committed: bool,
}

impl<'a, F> CreatedDirectoryGuard<'a, F>
where
    F: InstallFileSystem,
{
    fn new(filesystem: &'a F, path: PathBuf, cleanup_when_empty: bool) -> Self {
        Self {
            filesystem,
            path,
            cleanup_when_empty,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl<F> Drop for CreatedDirectoryGuard<'_, F>
where
    F: InstallFileSystem,
{
    fn drop(&mut self) {
        if self.cleanup_when_empty
            && !self.committed
            && self
                .filesystem
                .read_directory(&self.path)
                .is_ok_and(|entries| entries.is_empty())
        {
            let _ = self.filesystem.remove_directory(&self.path);
        }
    }
}

impl<'a, F> StagingGuard<'a, F>
where
    F: InstallFileSystem,
{
    fn new(filesystem: &'a F, path: PathBuf) -> Self {
        Self {
            filesystem,
            path,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl<F> Drop for StagingGuard<'_, F>
where
    F: InstallFileSystem,
{
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.filesystem.remove_directory(&self.path);
        }
    }
}
