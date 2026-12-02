use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    str::FromStr,
};

use rust_tool_config::{Config, ToolchainComponent, ToolchainTrack, VersionParser};
use rust_tool_lock::{Lockfile, ToolchainLock};
use rust_tool_model::{ProfilePlan, SemverVersion, ToolchainId};
use tempfile::tempdir;

use crate::{
    CommandOutput, CommandRequest, InstallOptions, InstallerError,
    command::CommandRunner,
    filesystem::InstallFileSystem,
    toolchain::{
        InstalledToolchainInventory, LockedManifestVerification, RustupProxyGenerator,
        ToolchainInstaller,
    },
};

pub(crate) struct Verifier;

pub(crate) struct VerificationRequest<'a, F, R> {
    pub(crate) filesystem: &'a F,
    pub(crate) runner: &'a R,
    pub(crate) config: &'a Config,
    pub(crate) lock: &'a Lockfile,
    pub(crate) plan: &'a ProfilePlan,
    pub(crate) options: &'a InstallOptions,
}

struct ProbeRequest<'a> {
    command: &'a str,
    argv: &'a [String],
    expected: &'a str,
    prefix: &'a Path,
    rustup_home: &'a Path,
}

impl Verifier {
    pub(crate) async fn verify<F, R>(
        request: VerificationRequest<'_, F, R>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        Self::validate(&request)?;
        Self::verify_commands(&request).await?;
        Self::verify_toolchains(&request).await
    }

    fn validate<F, R>(request: &VerificationRequest<'_, F, R>) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        request.lock.validate(request.config)?;
        for path in [request.options.prefix(), request.options.rustup_home()] {
            if !path.is_absolute() {
                return Err(InstallerError::InvalidPrefix {
                    prefix: path.to_path_buf(),
                });
            }
        }
        let expected = request
            .config
            .profile_plan(&request.plan.profile, &request.plan.host)?;
        if expected != *request.plan {
            return Err(InstallerError::PlanMismatch {
                profile: request.plan.profile.to_string(),
                host: request.plan.host.to_string(),
            });
        }
        if !request
            .filesystem
            .directory_exists(request.options.rustup_home())?
        {
            return Err(InstallerError::Verification {
                command: "rustup".to_owned(),
                message: format!(
                    "Rustup home `{}` is missing",
                    request.options.rustup_home().display()
                ),
            });
        }
        Ok(())
    }

    async fn verify_commands<F, R>(
        request: &VerificationRequest<'_, F, R>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let prefix = request.options.prefix();
        let mut commands =
            RustupProxyGenerator::commands_for_profile(request.config, request.plan)?;
        for tool_id in &request.plan.tools {
            let Some(tool_config) = request.config.tools().get(tool_id) else {
                return Err(InstallerError::Verification {
                    command: tool_id.to_string(),
                    message: "profile references a missing configured tool".to_owned(),
                });
            };
            let artifact_target = request
                .plan
                .host
                .artifact_triple(tool_config.artifact_libc())?;
            let Some(tool_lock) = request.lock.tools().get(tool_id) else {
                return Err(InstallerError::MissingArtifact {
                    profile: request.plan.profile.to_string(),
                    target: artifact_target.to_string(),
                });
            };
            let Some(artifact) = tool_lock.artifacts.get(&artifact_target.to_string()) else {
                return Err(InstallerError::MissingArtifact {
                    profile: request.plan.profile.to_string(),
                    target: artifact_target.to_string(),
                });
            };
            for command in artifact.binaries.keys() {
                if !commands.insert(command.clone()) {
                    return Err(InstallerError::CommandCollision {
                        command: command.to_string(),
                    });
                }
            }
            let expected_version = tool_lock.version.to_string();
            let probe = ProbeRequest {
                command: tool_id.as_str(),
                argv: tool_config.version_probe().argv(),
                expected: &expected_version,
                prefix,
                rustup_home: request.options.rustup_home(),
            };
            Self::run_probe(request.runner, &probe, tool_config.version_probe().parser()).await?;
        }
        for command in commands {
            let path = prefix.join("bin").join(command.as_str());
            if !request.filesystem.is_executable(&path)? {
                return Err(InstallerError::Verification {
                    command: command.to_string(),
                    message: format!("`{}` is missing or not executable", path.display()),
                });
            }
        }
        Ok(())
    }

    async fn verify_toolchains<F, R>(
        request: &VerificationRequest<'_, F, R>,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let listed = Self::run_rustup(request, &["toolchain", "list"]).await?;
        for id in &request.plan.toolchains {
            let Some(config) = request.config.toolchains().get(id) else {
                return Err(InstallerError::MissingComponent {
                    toolchain: id.to_string(),
                    component: "configuration".to_owned(),
                });
            };
            let Some(lock) = request.lock.toolchains().get(id) else {
                return Err(InstallerError::MissingToolchainHost {
                    toolchain: id.to_string(),
                    host: request.plan.host.to_string(),
                });
            };
            let channel = Self::channel(config.track());
            let host_toolchain = format!("{channel}-{}", request.plan.host);
            if !listed
                .stdout()
                .lines()
                .any(|line| line.starts_with(&host_toolchain))
            {
                return Err(InstallerError::Verification {
                    command: "rustup toolchain list".to_owned(),
                    message: format!("Rustup does not list `{host_toolchain}`"),
                });
            }
            Self::verify_compiler(request, id, channel, lock).await?;
            ToolchainInstaller::verify_locked_manifest(LockedManifestVerification {
                filesystem: request.filesystem,
                config: request.config,
                plan: request.plan,
                rustup_home: request.options.rustup_home(),
                host_toolchain: &host_toolchain,
                id,
                lock,
            })?;
            Self::verify_components_and_targets(request, id, channel, config.components(), lock)
                .await?;
        }
        Ok(())
    }

    async fn verify_compiler<F, R>(
        request: &VerificationRequest<'_, F, R>,
        id: &ToolchainId,
        channel: &str,
        lock: &ToolchainLock,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let expected = SemverVersion::from_str(&lock.compiler_version).map_err(|reason| {
            InstallerError::Verification {
                command: "rustc".to_owned(),
                message: reason,
            }
        })?;
        let argv = [
            "rustc".to_owned(),
            format!("+{channel}"),
            "--version".to_owned(),
        ];
        let probe = ProbeRequest {
            command: "rustc",
            argv: &argv,
            expected: &expected.to_string(),
            prefix: request.options.prefix(),
            rustup_home: request.options.rustup_home(),
        };
        Self::run_probe(request.runner, &probe, VersionParser::SemverToken)
            .await
            .map_err(|error| match error {
                InstallerError::Verification { command, message } => InstallerError::Verification {
                    command: format!("{command} +{id}"),
                    message,
                },
                other => other,
            })
    }

    async fn verify_components_and_targets<F, R>(
        request: &VerificationRequest<'_, F, R>,
        id: &ToolchainId,
        channel: &str,
        components: &[ToolchainComponent],
        lock: &ToolchainLock,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let installed_components = Self::run_rustup(
            request,
            &["component", "list", "--installed", "--toolchain", channel],
        )
        .await?;
        let installed_targets = Self::run_rustup(
            request,
            &["target", "list", "--installed", "--toolchain", channel],
        )
        .await?;
        ToolchainInstaller::verify_installed_inventory(InstalledToolchainInventory {
            id,
            channel,
            host: &request.plan.host,
            configured_components: components,
            required_targets: &request.plan.rust_targets,
            lock,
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
        })?;
        for target in &request.plan.rust_targets {
            let name = target.to_string();
            let argv = [
                "rustc".to_owned(),
                format!("+{channel}"),
                "--print".to_owned(),
                "target-libdir".to_owned(),
                "--target".to_owned(),
                name.clone(),
            ];
            let probe = ProbeRequest {
                command: "rustc",
                argv: &argv,
                expected: "",
                prefix: request.options.prefix(),
                rustup_home: request.options.rustup_home(),
            };
            let output = Self::run_command(request.runner, &probe).await?;
            let directory = PathBuf::from(output.stdout().trim());
            if !request.filesystem.directory_exists(&directory)? {
                return Err(InstallerError::Verification {
                    command: format!("rustc +{channel} --print target-libdir --target {name}"),
                    message: format!(
                        "target library directory `{}` is missing",
                        directory.display()
                    ),
                });
            }
        }
        Ok(())
    }

    async fn run_rustup<F, R>(
        request: &VerificationRequest<'_, F, R>,
        arguments: &[&str],
    ) -> Result<CommandOutput, InstallerError>
    where
        F: InstallFileSystem,
        R: CommandRunner,
    {
        let path = request.options.prefix().join("bin/rustup");
        let command = CommandRequest::new(path, request.options.prefix())
            .with_arguments(arguments)
            .with_environment(Self::verification_environment(
                request.options.prefix(),
                request.options.rustup_home(),
            )?)
            .clearing_environment();
        Self::ensure_success(request.runner, "rustup", &command).await
    }

    async fn run_probe<R>(
        runner: &R,
        probe: &ProbeRequest<'_>,
        parser: VersionParser,
    ) -> Result<(), InstallerError>
    where
        R: CommandRunner,
    {
        let output = Self::run_command(runner, probe).await?;
        let actual = Self::parse_version(&format!("{}\n{}", output.stdout(), output.stderr()))
            .ok_or_else(|| InstallerError::Verification {
                command: probe.command.to_owned(),
                message: "version probe output contains no semantic version".to_owned(),
            })?;
        let expected = SemverVersion::from_str(probe.expected).map_err(|reason| {
            InstallerError::Verification {
                command: probe.command.to_owned(),
                message: format!("locked version is invalid: {reason}"),
            }
        })?;
        match parser {
            VersionParser::SemverToken if actual == expected => Ok(()),
            VersionParser::SemverToken => Err(InstallerError::Verification {
                command: probe.command.to_owned(),
                message: format!("expected {expected}, found {actual}"),
            }),
        }
    }

    async fn run_command<R>(
        runner: &R,
        probe: &ProbeRequest<'_>,
    ) -> Result<CommandOutput, InstallerError>
    where
        R: CommandRunner,
    {
        let Some(program) = probe.argv.first() else {
            return Err(InstallerError::Verification {
                command: probe.command.to_owned(),
                message: "verification command has no executable".to_owned(),
            });
        };
        let command_path = probe.prefix.join("bin").join(program);
        let cargo_home = tempdir().map_err(|error| InstallerError::io("CARGO_HOME", error))?;
        let mut environment = Self::verification_environment(probe.prefix, probe.rustup_home)?;
        environment.insert(
            OsString::from("CARGO_HOME"),
            cargo_home.path().as_os_str().to_owned(),
        );
        let command = CommandRequest::new(command_path, probe.prefix)
            .with_arguments(probe.argv.iter().skip(1))
            .with_environment(environment)
            .clearing_environment();
        Self::ensure_success(runner, probe.command, &command).await
    }

    async fn ensure_success<R>(
        runner: &R,
        name: &str,
        command: &CommandRequest,
    ) -> Result<CommandOutput, InstallerError>
    where
        R: CommandRunner,
    {
        let output = runner
            .run(command)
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

    fn verification_environment(
        prefix: &Path,
        rustup_home: &Path,
    ) -> Result<BTreeMap<OsString, OsString>, InstallerError> {
        let mut environment = BTreeMap::from([
            (OsString::from("PATH"), Self::verification_path(prefix)?),
            (OsString::from("HOME"), prefix.as_os_str().to_owned()),
            (
                OsString::from("RUSTUP_HOME"),
                rustup_home.as_os_str().to_owned(),
            ),
        ]);
        for key in ["NIX_LD", "NIX_LD_LIBRARY_PATH"] {
            if let Some(value) = env::var_os(key) {
                environment.insert(OsString::from(key), value);
            }
        }
        Ok(environment)
    }

    fn verification_path(prefix: &Path) -> Result<OsString, InstallerError> {
        let mut paths = vec![
            prefix.join("bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ];
        if let Some(existing) = env::var_os("PATH") {
            paths.extend(env::split_paths(&existing));
        }
        env::join_paths(paths).map_err(|error| InstallerError::Verification {
            command: "PATH".to_owned(),
            message: error.to_string(),
        })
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
}
