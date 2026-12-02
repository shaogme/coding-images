use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    path::Path,
    str::FromStr,
    sync::Arc,
};

use rust_tool_config::{Config, ToolchainComponent, ToolchainTrack};
use rust_tool_lock::{Lockfile, ToolchainLock};
use rust_tool_model::{
    CommandId, HostTriple, ProfilePlan, SemverVersion, TargetTriple, ToolchainId,
};
use rust_tool_net::HttpClient;

use crate::{
    CommandOutput, CommandRequest, CommandRunner, InstallFileSystem, InstallerError,
    mirror::{DistributionRequest, RustupDistributionMirror},
};

pub(crate) struct RustupInstallRequest<'a> {
    pub(crate) config: &'a Config,
    pub(crate) lock: &'a Lockfile,
    pub(crate) plan: &'a ProfilePlan,
    pub(crate) host: &'a HostTriple,
    pub(crate) rustup_home: &'a Path,
    pub(crate) cargo_home: &'a Path,
    pub(crate) release_root: &'a Path,
    pub(crate) scratch_root: &'a Path,
    pub(crate) rustup_init: Option<&'a Path>,
}

struct RustupCommand<'a> {
    binary: &'a Path,
    working_directory: &'a Path,
    rustup_home: &'a Path,
    cargo_home: &'a Path,
    arguments: Vec<String>,
    distribution_server: Option<&'a str>,
}

const BASE_PROXIES: [&str; 3] = ["cargo", "rustc", "rustdoc"];
const CLIPPY_PROXIES: [&str; 2] = ["clippy-driver", "cargo-clippy"];
const MIRI_PROXIES: [&str; 1] = ["cargo-miri"];
const RUSTFMT_PROXIES: [&str; 2] = ["rustfmt", "cargo-fmt"];

pub(crate) struct RustupProxyGenerator;

impl RustupProxyGenerator {
    pub(crate) fn commands_for_profile(
        config: &Config,
        plan: &ProfilePlan,
    ) -> Result<BTreeSet<CommandId>, InstallerError> {
        let mut commands = Self::parse_commands(&BASE_PROXIES)?;
        for id in &plan.toolchains {
            let Some(toolchain) = config.toolchains().get(id) else {
                return Err(InstallerError::MissingComponent {
                    toolchain: id.to_string(),
                    component: "configuration".to_owned(),
                });
            };
            for component in toolchain.components() {
                let names = match component {
                    ToolchainComponent::Clippy => CLIPPY_PROXIES.as_slice(),
                    ToolchainComponent::Miri => MIRI_PROXIES.as_slice(),
                    ToolchainComponent::RustSrc => continue,
                    ToolchainComponent::Rustfmt => RUSTFMT_PROXIES.as_slice(),
                };
                commands.extend(Self::parse_commands(names)?);
            }
        }
        Ok(commands)
    }

    pub(crate) fn write<F>(
        filesystem: &F,
        commands: &BTreeSet<CommandId>,
        root: &Path,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        let bin = root.join("bin");
        filesystem.create_directory(&bin)?;
        for command in commands {
            if command.as_str() != "rustup" {
                filesystem.create_symlink(Path::new("rustup"), &bin.join(command.as_str()))?;
            }
        }
        Ok(())
    }

    fn parse_commands(names: &[&str]) -> Result<BTreeSet<CommandId>, InstallerError> {
        names
            .iter()
            .map(|name| {
                CommandId::from_str(name).map_err(|_| InstallerError::Verification {
                    command: name.to_string(),
                    message: "invalid Rustup proxy command".to_owned(),
                })
            })
            .collect()
    }
}

pub(crate) struct ToolchainInstaller;

struct ToolchainVerification<'a, F, R> {
    filesystem: &'a F,
    runner: &'a R,
    rustup_binary: &'a Path,
    install: &'a RustupInstallRequest<'a>,
    id: &'a ToolchainId,
    channel: &'a str,
    configured_components: &'a [ToolchainComponent],
    lock: &'a ToolchainLock,
}

pub(crate) struct LockedManifestVerification<'a, F> {
    pub(crate) filesystem: &'a F,
    pub(crate) config: &'a Config,
    pub(crate) plan: &'a ProfilePlan,
    pub(crate) rustup_home: &'a Path,
    pub(crate) host_toolchain: &'a str,
    pub(crate) id: &'a ToolchainId,
    pub(crate) lock: &'a ToolchainLock,
}

pub(crate) struct InstalledToolchainInventory<'a> {
    pub(crate) id: &'a ToolchainId,
    pub(crate) channel: &'a str,
    pub(crate) host: &'a HostTriple,
    pub(crate) configured_components: &'a [ToolchainComponent],
    pub(crate) required_targets: &'a [TargetTriple],
    pub(crate) lock: &'a ToolchainLock,
    pub(crate) installed_components: BTreeSet<String>,
    pub(crate) installed_targets: BTreeSet<String>,
}

impl ToolchainInstaller {
    pub(crate) async fn install<F, R>(
        filesystem: &Arc<F>,
        runner: &R,
        client: &HttpClient,
        request: &RustupInstallRequest<'_>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        filesystem.create_directory(request.rustup_home)?;
        filesystem.create_directory(request.cargo_home)?;
        let rustup_binary = request.release_root.join("bin/rustup");
        if let Some(rustup_init) = request.rustup_init {
            Self::bootstrap(filesystem.as_ref(), runner, rustup_init, request).await?;
            let installed = request.cargo_home.join("bin/rustup");
            if !filesystem.is_executable(&installed)? {
                return Err(InstallerError::Verification {
                    command: "rustup-init".to_owned(),
                    message: "bootstrap did not create a Rustup executable".to_owned(),
                });
            }
            filesystem.create_directory(rustup_binary.parent().unwrap_or(request.release_root))?;
            filesystem.copy_file(&installed, &rustup_binary)?;
            filesystem.set_executable(&rustup_binary)?;
            let commands =
                RustupProxyGenerator::commands_for_profile(request.config, request.plan)?;
            RustupProxyGenerator::write(filesystem.as_ref(), &commands, request.release_root)?;
        } else if !filesystem.is_executable(&rustup_binary)? {
            return Err(InstallerError::Verification {
                command: "rustup".to_owned(),
                message: format!("`{}` is missing or not executable", rustup_binary.display()),
            });
        }

        Self::run_rustup(
            runner,
            &RustupCommand {
                binary: &rustup_binary,
                working_directory: request.scratch_root,
                rustup_home: request.rustup_home,
                cargo_home: request.cargo_home,
                arguments: vec![
                    "set".to_owned(),
                    "auto-self-update".to_owned(),
                    "disable".to_owned(),
                ],
                distribution_server: None,
            },
        )
        .await?;
        Self::run_rustup(
            runner,
            &RustupCommand {
                binary: &rustup_binary,
                working_directory: request.scratch_root,
                rustup_home: request.rustup_home,
                cargo_home: request.cargo_home,
                arguments: vec![
                    "set".to_owned(),
                    "auto-install".to_owned(),
                    "disable".to_owned(),
                ],
                distribution_server: None,
            },
        )
        .await?;

        let mut stable_installed = false;
        for id in &request.plan.toolchains {
            let Some(toolchain_config) = request.config.toolchains().get(id) else {
                return Err(InstallerError::MissingComponent {
                    toolchain: id.to_string(),
                    component: "configuration".to_owned(),
                });
            };
            let Some(lock) = request.lock.toolchains().get(id) else {
                return Err(InstallerError::MissingToolchainHost {
                    toolchain: id.to_string(),
                    host: request.host.to_string(),
                });
            };
            let channel = Self::channel(toolchain_config.track());
            let distribution_request = DistributionRequest {
                id,
                config: request.config,
                lock,
                plan: request.plan,
                scratch_root: request.scratch_root,
                rustup_home: request.rustup_home,
            };
            let distribution = RustupDistributionMirror::prepare(
                filesystem.as_ref(),
                client,
                &distribution_request,
                channel,
            )
            .await?;
            let mut arguments = vec![
                "toolchain".to_owned(),
                "install".to_owned(),
                channel.to_owned(),
                "--profile".to_owned(),
                "minimal".to_owned(),
            ];
            for component in Self::components(toolchain_config.components()) {
                arguments.push("--component".to_owned());
                arguments.push(component);
            }
            for target in &request.plan.rust_targets {
                arguments.push("--target".to_owned());
                arguments.push(target.to_string());
            }
            arguments.push("--no-self-update".to_owned());
            Self::run_rustup(
                runner,
                &RustupCommand {
                    binary: &rustup_binary,
                    working_directory: request.scratch_root,
                    rustup_home: request.rustup_home,
                    cargo_home: request.cargo_home,
                    arguments,
                    distribution_server: Some(distribution.server_url()),
                },
            )
            .await?;
            Self::verify_toolchain(ToolchainVerification {
                filesystem: filesystem.as_ref(),
                runner,
                rustup_binary: &rustup_binary,
                install: request,
                id,
                channel,
                configured_components: toolchain_config.components(),
                lock,
            })
            .await?;
            stable_installed |= toolchain_config.track() == ToolchainTrack::Stable;
        }

        if stable_installed {
            Self::run_rustup(
                runner,
                &RustupCommand {
                    binary: &rustup_binary,
                    working_directory: request.scratch_root,
                    rustup_home: request.rustup_home,
                    cargo_home: request.cargo_home,
                    arguments: vec!["default".to_owned(), "stable".to_owned()],
                    distribution_server: None,
                },
            )
            .await?;
        }
        filesystem.set_tree_accessible(request.rustup_home)?;
        Ok(())
    }

    pub(crate) fn verify_locked_manifest<F>(
        request: LockedManifestVerification<'_, F>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        RustupDistributionMirror::verify_receipt(
            request.filesystem,
            &DistributionRequest {
                id: request.id,
                config: request.config,
                lock: request.lock,
                plan: request.plan,
                scratch_root: request.rustup_home,
                rustup_home: request.rustup_home,
            },
            request.host_toolchain,
        )
    }

    async fn bootstrap<F, R>(
        filesystem: &F,
        runner: &R,
        rustup_init: &Path,
        request: &RustupInstallRequest<'_>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let arguments = [
            "--yes".to_owned(),
            "--default-toolchain".to_owned(),
            "none".to_owned(),
            "--no-modify-path".to_owned(),
            "--profile".to_owned(),
            "minimal".to_owned(),
            "--default-host".to_owned(),
            request.host.to_string(),
        ];
        let mut environment = BTreeMap::from([
            (
                OsString::from("RUSTUP_HOME"),
                request.rustup_home.as_os_str().to_owned(),
            ),
            (
                OsString::from("CARGO_HOME"),
                request.cargo_home.as_os_str().to_owned(),
            ),
            (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
        ]);
        Self::preserve_nix_loader_environment(&mut environment);
        let command = CommandRequest::new(rustup_init, request.scratch_root)
            .with_arguments(arguments)
            .with_environment(environment)
            .clearing_environment();
        Self::ensure_success(runner, "rustup-init", &command).await?;
        if !filesystem.directory_exists(&request.cargo_home.join("bin"))? {
            return Err(InstallerError::Verification {
                command: "rustup-init".to_owned(),
                message: "bootstrap did not create the Cargo home bin directory".to_owned(),
            });
        }
        Ok(())
    }

    async fn verify_toolchain<F, R>(
        verification: ToolchainVerification<'_, F, R>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let host_toolchain = format!("{}-{}", verification.channel, verification.install.host);
        let list = Self::run_rustup(
            verification.runner,
            &RustupCommand {
                binary: verification.rustup_binary,
                working_directory: verification.install.scratch_root,
                rustup_home: verification.install.rustup_home,
                cargo_home: verification.install.cargo_home,
                arguments: vec!["toolchain".to_owned(), "list".to_owned()],
                distribution_server: None,
            },
        )
        .await?;
        if !list
            .stdout()
            .lines()
            .any(|line| line.starts_with(&host_toolchain))
        {
            return Err(InstallerError::Verification {
                command: "rustup toolchain list".to_owned(),
                message: format!("Rustup did not register `{host_toolchain}`"),
            });
        }

        let rustc = Self::run_rustc(
            verification.runner,
            verification.rustup_binary,
            verification.install,
            verification.channel,
        )
        .await?;
        Self::verify_compiler_output(
            verification.id,
            &verification.lock.compiler_version,
            rustc.stdout(),
            rustc.stderr(),
        )?;
        Self::verify_locked_manifest(LockedManifestVerification {
            filesystem: verification.filesystem,
            config: verification.install.config,
            plan: verification.install.plan,
            rustup_home: verification.install.rustup_home,
            host_toolchain: &host_toolchain,
            id: verification.id,
            lock: verification.lock,
        })?;
        Self::verify_components_and_targets(&verification).await
    }

    async fn run_rustc<R>(
        runner: &R,
        rustup_binary: &Path,
        request: &RustupInstallRequest<'_>,
        channel: &str,
    ) -> Result<CommandOutput, InstallerError>
    where
        R: CommandRunner,
    {
        Self::run_rustup(
            runner,
            &RustupCommand {
                binary: rustup_binary,
                working_directory: request.scratch_root,
                rustup_home: request.rustup_home,
                cargo_home: request.cargo_home,
                arguments: vec![
                    "run".to_owned(),
                    channel.to_owned(),
                    "rustc".to_owned(),
                    "--version".to_owned(),
                ],
                distribution_server: None,
            },
        )
        .await
    }

    async fn verify_components_and_targets<F, R>(
        verification: &ToolchainVerification<'_, F, R>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let installed_components = Self::run_rustup(
            verification.runner,
            &RustupCommand {
                binary: verification.rustup_binary,
                working_directory: verification.install.scratch_root,
                rustup_home: verification.install.rustup_home,
                cargo_home: verification.install.cargo_home,
                arguments: vec![
                    "component".to_owned(),
                    "list".to_owned(),
                    "--installed".to_owned(),
                    "--toolchain".to_owned(),
                    verification.channel.to_owned(),
                ],
                distribution_server: None,
            },
        )
        .await?;
        let installed_targets = Self::run_rustup(
            verification.runner,
            &RustupCommand {
                binary: verification.rustup_binary,
                working_directory: verification.install.scratch_root,
                rustup_home: verification.install.rustup_home,
                cargo_home: verification.install.cargo_home,
                arguments: vec![
                    "target".to_owned(),
                    "list".to_owned(),
                    "--installed".to_owned(),
                    "--toolchain".to_owned(),
                    verification.channel.to_owned(),
                ],
                distribution_server: None,
            },
        )
        .await?;
        Self::verify_installed_inventory(InstalledToolchainInventory {
            id: verification.id,
            channel: verification.channel,
            host: verification.install.host,
            configured_components: verification.configured_components,
            required_targets: &verification.install.plan.rust_targets,
            lock: verification.lock,
            installed_components: installed_components
                .stdout()
                .lines()
                .map(str::to_owned)
                .collect(),
            installed_targets: installed_targets
                .stdout()
                .lines()
                .map(str::to_owned)
                .collect(),
        })
    }

    pub(crate) fn verify_installed_inventory(
        inventory: InstalledToolchainInventory<'_>,
    ) -> Result<(), InstallerError> {
        for component in ["cargo", "rustc", "rust-std"].into_iter().chain(
            inventory
                .configured_components
                .iter()
                .map(Self::component_name),
        ) {
            let expected = if component == "rust-src" {
                "rust-src".to_owned()
            } else {
                format!("{component}-{}", inventory.host)
            };
            if !inventory.installed_components.contains(&expected) {
                return Err(InstallerError::Verification {
                    command: format!(
                        "rustup component list --installed --toolchain {}",
                        inventory.channel
                    ),
                    message: format!(
                        "toolchain `{}` is missing component `{expected}`",
                        inventory.id
                    ),
                });
            }
        }
        for target in inventory.required_targets {
            let name = target.to_string();
            if !inventory.installed_targets.contains(&name)
                || !inventory.lock.targets.contains_key(&name)
            {
                return Err(InstallerError::Verification {
                    command: format!(
                        "rustup target list --installed --toolchain {}",
                        inventory.channel
                    ),
                    message: format!(
                        "toolchain `{}` is missing locked target `{name}`",
                        inventory.id
                    ),
                });
            }
        }
        Ok(())
    }

    async fn run_rustup<R>(
        runner: &R,
        command: &RustupCommand<'_>,
    ) -> Result<CommandOutput, InstallerError>
    where
        R: CommandRunner,
    {
        let search_path = env::join_paths([
            command.cargo_home.join("bin"),
            Path::new("/usr/bin").to_path_buf(),
            Path::new("/bin").to_path_buf(),
        ])
        .map_err(|error| InstallerError::Verification {
            command: "PATH".to_owned(),
            message: error.to_string(),
        })?;
        let mut environment = BTreeMap::from([
            (
                OsString::from("RUSTUP_HOME"),
                command.rustup_home.as_os_str().to_owned(),
            ),
            (
                OsString::from("CARGO_HOME"),
                command.cargo_home.as_os_str().to_owned(),
            ),
            (OsString::from("PATH"), search_path),
        ]);
        Self::preserve_nix_loader_environment(&mut environment);
        if let Some(server) = command.distribution_server {
            environment.insert(OsString::from("RUSTUP_DIST_SERVER"), OsString::from(server));
        }
        let request = CommandRequest::new(command.binary, command.working_directory)
            .with_arguments(&command.arguments)
            .with_environment(environment)
            .clearing_environment();
        Self::ensure_success(runner, "rustup", &request).await
    }

    async fn ensure_success<R>(
        runner: &R,
        name: &str,
        request: &CommandRequest,
    ) -> Result<CommandOutput, InstallerError>
    where
        R: CommandRunner,
    {
        let output = runner
            .run(request)
            .await
            .map_err(|message| InstallerError::Verification {
                command: name.to_owned(),
                message,
            })?;
        if output.success() {
            Ok(output)
        } else {
            Err(InstallerError::Verification {
                command: name.to_owned(),
                message: format!(
                    "process exited with {}: {}",
                    output.status(),
                    output.stderr()
                ),
            })
        }
    }

    fn verify_compiler_output(
        id: &ToolchainId,
        expected: &str,
        stdout: &str,
        stderr: &str,
    ) -> Result<(), InstallerError> {
        let actual = Self::parse_version(&format!("{stdout}\n{stderr}"));
        let expected =
            SemverVersion::from_str(expected).map_err(|message| InstallerError::Verification {
                command: format!("rustc +{id} --version"),
                message,
            })?;
        if actual.as_ref() != Some(&expected) {
            return Err(InstallerError::Verification {
                command: format!("rustc +{id} --version"),
                message: format!("expected {expected}, found {actual:?}"),
            });
        }
        Ok(())
    }

    fn parse_version(output: &str) -> Option<SemverVersion> {
        output
            .split(|character: char| {
                !(character.is_ascii_alphanumeric() || matches!(character, '.' | '+' | '-'))
            })
            .find_map(|token| {
                SemverVersion::from_str(token.strip_prefix('v').unwrap_or(token)).ok()
            })
    }

    fn channel(track: ToolchainTrack) -> &'static str {
        match track {
            ToolchainTrack::Stable => "stable",
            ToolchainTrack::Nightly => "nightly",
        }
    }

    fn component_name(component: &ToolchainComponent) -> &'static str {
        match component {
            ToolchainComponent::Clippy => "clippy",
            ToolchainComponent::Miri => "miri",
            ToolchainComponent::RustSrc => "rust-src",
            ToolchainComponent::Rustfmt => "rustfmt",
        }
    }

    fn components(components: &[ToolchainComponent]) -> Vec<String> {
        components
            .iter()
            .map(|component| Self::component_name(component).to_owned())
            .collect()
    }

    fn preserve_nix_loader_environment(environment: &mut BTreeMap<OsString, OsString>) {
        for key in ["NIX_LD", "NIX_LD_LIBRARY_PATH"] {
            if let Some(value) = env::var_os(key) {
                environment.insert(OsString::from(key), value);
            }
        }
    }
}
