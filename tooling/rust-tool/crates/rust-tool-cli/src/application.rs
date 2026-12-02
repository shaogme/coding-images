use std::{
    env::consts::{ARCH, OS},
    error::Error,
    fmt::{Display, Formatter, Result as FmtResult},
    fs,
    path::Path,
    process::Command as ProcessCommand,
    str::FromStr,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use rust_tool_config::Config;
use rust_tool_installer::{InstallOptions, Installer};
use rust_tool_lock::Lockfile;
use rust_tool_model::{ArtifactTriple, HostTriple, ProfileId, ProfilePlan, ToolId};
use rust_tool_net::{HttpClient, HttpOptions};
use rust_tool_resolver::{Resolver, UpdateOptions};
use tracing::debug;

use crate::args::{Cli, Command, InstallArgs, ListArgs, LockCommand, UpdateArgs, VerifyArgs};

#[derive(Debug)]
pub(super) struct CliError {
    message: String,
}

struct ManagerState {
    config: Config,
    lock: Lockfile,
}

struct CivilDate {
    year: i64,
    month: i64,
    day: i64,
}

pub(super) struct Application;

impl CliError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl Display for CliError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        formatter.write_str(&self.message)
    }
}

impl Error for CliError {}

impl ManagerState {
    fn load(config_path: &Path, lock_path: &Path) -> Result<Self, CliError> {
        let config = Application::load_config(config_path)?;
        let lock = Lockfile::read(lock_path).map_err(|error| {
            CliError::new(format!(
                "failed to read lock `{}`: {error}",
                lock_path.display()
            ))
        })?;
        lock.validate(&config)
            .map_err(|error| CliError::new(format!("invalid config/lock state: {error}")))?;
        debug!(config = %config_path.display(), lock = %lock_path.display(), "validated rust-tool state");
        Ok(Self { config, lock })
    }
}

impl Application {
    pub(super) async fn run(cli: Cli) -> Result<(), CliError> {
        let config_path = cli.config_path().to_path_buf();
        let lock_path = cli.lock_path().to_path_buf();
        match cli.command() {
            Command::Validate => Self::validate(&config_path, &lock_path),
            Command::Lock { command } => match command {
                LockCommand::Check => Self::check_lock(&config_path, &lock_path),
                LockCommand::Update(arguments) => {
                    Self::update_lock(&config_path, &lock_path, &arguments).await
                }
            },
            Command::Install(arguments) => {
                Self::install(&config_path, &lock_path, &arguments).await
            }
            Command::Verify(arguments) => Self::verify(&config_path, &lock_path, &arguments).await,
            Command::List(arguments) => Self::list(&config_path, &lock_path, &arguments),
        }
    }

    fn validate(config_path: &Path, lock_path: &Path) -> Result<(), CliError> {
        ManagerState::load(config_path, lock_path)?;
        println!("config and lock are valid");
        Ok(())
    }

    fn check_lock(config_path: &Path, lock_path: &Path) -> Result<(), CliError> {
        ManagerState::load(config_path, lock_path)?;
        println!("lock is valid and matches the config");
        Ok(())
    }

    async fn update_lock(
        config_path: &Path,
        lock_path: &Path,
        arguments: &UpdateArgs,
    ) -> Result<(), CliError> {
        let config = Self::load_config(config_path)?;
        let mut options = UpdateOptions::new(Self::timestamp_now()?);
        if let Some(tool) = arguments.tool() {
            let tool_id = ToolId::new(tool)
                .map_err(|error| CliError::new(format!("invalid tool id: {error}")))?;
            options = options.with_tool(tool_id);
        }
        if let Some(target) = arguments.artifact_target() {
            let artifact_target = ArtifactTriple::from_str(target)
                .map_err(|error| CliError::new(format!("invalid artifact target: {error}")))?;
            options = options.with_artifact_target(artifact_target);
        }
        if arguments.check() {
            options = options.with_check_only(true);
        }
        let resolver = Resolver::new(Arc::new(Self::http_client(config.download_concurrency())?));
        let outcome = resolver
            .update_file(&config, lock_path, &options)
            .await
            .map_err(|error| CliError::new(error.to_string()))?;
        if arguments.check() {
            println!("lock is up to date");
        } else if outcome.changed() {
            println!("updated lock `{}`", lock_path.display());
        } else {
            println!("lock is already up to date");
        }
        Ok(())
    }

    async fn install(
        config_path: &Path,
        lock_path: &Path,
        arguments: &InstallArgs,
    ) -> Result<(), CliError> {
        let state = ManagerState::load(config_path, lock_path)?;
        let plan = Self::profile_plan(&state.config, arguments.profile(), arguments.host())?;
        let installer = Installer::new(Self::http_client(state.config.download_concurrency())?);
        installer
            .install(
                &state.config,
                &state.lock,
                &plan,
                &InstallOptions::new(arguments.prefix()).with_rustup_home(arguments.rustup_home()),
            )
            .await
            .map_err(|error| CliError::new(error.to_string()))?;
        println!(
            "installed profile `{}` for host `{}` into `{}`",
            plan.profile,
            plan.host,
            arguments.prefix().display()
        );
        Ok(())
    }

    async fn verify(
        config_path: &Path,
        lock_path: &Path,
        arguments: &VerifyArgs,
    ) -> Result<(), CliError> {
        let state = ManagerState::load(config_path, lock_path)?;
        let plan = Self::profile_plan(&state.config, arguments.profile(), arguments.host())?;
        let installer = Installer::new(Self::http_client(state.config.download_concurrency())?);
        installer
            .verify(
                &state.config,
                &state.lock,
                &plan,
                &InstallOptions::new(arguments.prefix()).with_rustup_home(arguments.rustup_home()),
            )
            .await
            .map_err(|error| CliError::new(error.to_string()))?;
        println!(
            "verified profile `{}` for host `{}`",
            plan.profile, plan.host
        );
        Ok(())
    }

    fn list(config_path: &Path, lock_path: &Path, arguments: &ListArgs) -> Result<(), CliError> {
        let state = ManagerState::load(config_path, lock_path)?;
        let selected_profile = arguments
            .profile()
            .map(|profile| {
                ProfileId::new(profile).map_err(|error| {
                    CliError::new(format!("invalid profile id `{profile}`: {error}"))
                })
            })
            .transpose()?;
        if let Some(profile_id) = &selected_profile {
            if !state.config.profiles().contains_key(profile_id) {
                return Err(CliError::new(format!("unknown profile `{profile_id}`")));
            }
            println!("profile {profile_id}");
        }
        for (tool_id, tool_config) in state.config.tools() {
            if selected_profile
                .as_ref()
                .is_some_and(|profile| !tool_config.profiles().contains(profile))
            {
                continue;
            }
            let tool_lock = &state.lock.tools()[tool_id];
            let commands = tool_config
                .commands()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",");
            println!("tool {tool_id} {} commands={commands}", tool_lock.version);
        }
        for toolchain_id in state.config.toolchains().keys() {
            let is_selected = selected_profile.as_ref().is_none_or(|profile| {
                state.config.profiles()[profile]
                    .toolchains()
                    .contains(toolchain_id)
            });
            if is_selected {
                let toolchain_lock = &state.lock.toolchains()[toolchain_id];
                println!(
                    "toolchain {toolchain_id} {} compiler={}",
                    toolchain_lock.version, toolchain_lock.compiler_version
                );
            }
        }
        Ok(())
    }

    fn profile_plan(
        config: &Config,
        profile: &str,
        host: Option<&str>,
    ) -> Result<ProfilePlan, CliError> {
        let profile_id = ProfileId::new(profile)
            .map_err(|error| CliError::new(format!("invalid profile id: {error}")))?;
        let host = match host {
            Some(host) => HostTriple::from_str(host)
                .map_err(|error| CliError::new(format!("invalid host triple: {error}")))?,
            None => Self::default_host()?,
        };
        config
            .profile_plan(&profile_id, &host)
            .map_err(|error| CliError::new(error.to_string()))
    }

    fn default_host() -> Result<HostTriple, CliError> {
        let architecture = ARCH;
        let operating_system = OS;
        let triple = match operating_system {
            "linux" => {
                let libc = Self::detect_linux_libc()?;
                match architecture {
                    "x86_64" => format!("x86_64-unknown-linux-{libc}"),
                    "aarch64" => format!("aarch64-unknown-linux-{libc}"),
                    _ => return Err(CliError::new("unsupported host architecture")),
                }
            }
            "macos" => match architecture {
                "x86_64" => "x86_64-apple-darwin".to_owned(),
                "aarch64" => "aarch64-apple-darwin".to_owned(),
                _ => return Err(CliError::new("unsupported host architecture")),
            },
            _ => {
                return Err(CliError::new(format!(
                    "cannot detect a supported host triple for {architecture}-{operating_system}"
                )));
            }
        };
        HostTriple::from_str(&triple)
            .map_err(|error| CliError::new(format!("failed to parse detected host: {error}")))
    }

    fn detect_linux_libc() -> Result<&'static str, CliError> {
        let output = ProcessCommand::new("ldd")
            .arg("--version")
            .output()
            .map_err(|error| CliError::new(format!("failed to detect host libc: {error}")))?;
        let version_output = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if let Some(libc) = Self::linux_libc_from_version_output(&version_output) {
            Ok(libc)
        } else {
            Err(CliError::new(
                "cannot detect host libc from `ldd --version` output",
            ))
        }
    }

    fn linux_libc_from_version_output(output: &str) -> Option<&'static str> {
        let output = output.to_ascii_lowercase();
        if output.contains("musl") {
            Some("musl")
        } else if output.contains("gnu libc") || output.contains("glibc") {
            Some("gnu")
        } else {
            None
        }
    }

    fn load_config(path: &Path) -> Result<Config, CliError> {
        let source = fs::read_to_string(path).map_err(|error| {
            CliError::new(format!(
                "failed to read config `{}`: {error}",
                path.display()
            ))
        })?;
        Config::from_toml(&source)
            .map_err(|error| CliError::new(format!("invalid config `{}`: {error}", path.display())))
    }

    fn http_client(max_concurrent_requests: usize) -> Result<HttpClient, CliError> {
        HttpClient::new(
            HttpOptions::default().with_max_concurrent_requests(max_concurrent_requests),
        )
        .map_err(|error| CliError::new(format!("failed to initialize HTTP client: {error}")))
    }

    fn timestamp_now() -> Result<String, CliError> {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| {
                CliError::new(format!("system clock is before Unix epoch: {error}"))
            })?;
        let days = i64::try_from(elapsed.as_secs() / 86_400)
            .map_err(|error| CliError::new(format!("system timestamp is out of range: {error}")))?;
        let seconds = elapsed.as_secs() % 86_400;
        let date = Self::civil_date(days);
        let hour = seconds / 3_600;
        let minute = seconds % 3_600 / 60;
        let second = seconds % 60;
        Ok(format!(
            "{:04}-{:02}-{:02}T{hour:02}:{minute:02}:{second:02}Z",
            date.year, date.month, date.day
        ))
    }

    fn civil_date(days_since_epoch: i64) -> CivilDate {
        let adjusted_days = days_since_epoch + 719_468;
        let era = if adjusted_days >= 0 {
            adjusted_days
        } else {
            adjusted_days - 146_096
        } / 146_097;
        let day_of_era = adjusted_days - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let mut year = year_of_era + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_prime = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
        let month = month_prime + if month_prime < 10 { 3 } else { -9 };
        year += if month <= 2 { 1 } else { 0 };
        CivilDate { year, month, day }
    }
}

#[cfg(test)]
mod tests {
    use super::Application;

    #[test]
    fn detects_runtime_libc_from_ldd_output() {
        assert_eq!(
            Application::linux_libc_from_version_output("ldd (GNU libc) 2.44"),
            Some("gnu")
        );
        assert_eq!(
            Application::linux_libc_from_version_output("musl libc (x86_64)"),
            Some("musl")
        );
        assert_eq!(
            Application::linux_libc_from_version_output("unrecognized ldd output"),
            None
        );
    }
}
