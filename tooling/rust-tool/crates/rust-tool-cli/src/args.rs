use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};

const DEFAULT_CONFIG: &str = "tooling/rust-tools.toml";
const DEFAULT_LOCK: &str = "tooling/rust-tools.lock.json";
const DEFAULT_PREFIX: &str = "/usr/local";
const DEFAULT_RUSTUP_HOME: &str = "/data/rustup";

#[derive(Debug, Args)]
pub(super) struct UpdateArgs {
    #[arg(long)]
    tool: Option<String>,
    #[arg(long)]
    artifact_target: Option<String>,
    #[arg(long)]
    check: bool,
}

impl UpdateArgs {
    pub(super) fn tool(&self) -> Option<&str> {
        self.tool.as_deref()
    }

    pub(super) fn artifact_target(&self) -> Option<&str> {
        self.artifact_target.as_deref()
    }

    pub(super) fn check(&self) -> bool {
        self.check
    }
}

#[derive(Debug, Args)]
pub(super) struct InstallArgs {
    #[arg(long)]
    profile: String,
    #[arg(long)]
    host: Option<String>,
    #[arg(long, default_value = DEFAULT_PREFIX)]
    prefix: PathBuf,
    #[arg(long, default_value = DEFAULT_RUSTUP_HOME)]
    rustup_home: PathBuf,
}

impl InstallArgs {
    pub(super) fn profile(&self) -> &str {
        &self.profile
    }

    pub(super) fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    pub(super) fn prefix(&self) -> &Path {
        &self.prefix
    }

    pub(super) fn rustup_home(&self) -> &Path {
        &self.rustup_home
    }
}

#[derive(Debug, Args)]
pub(super) struct VerifyArgs {
    #[arg(long)]
    profile: String,
    #[arg(long)]
    host: Option<String>,
    #[arg(long, default_value = DEFAULT_PREFIX)]
    prefix: PathBuf,
    #[arg(long, default_value = DEFAULT_RUSTUP_HOME)]
    rustup_home: PathBuf,
}

impl VerifyArgs {
    pub(super) fn profile(&self) -> &str {
        &self.profile
    }

    pub(super) fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    pub(super) fn prefix(&self) -> &Path {
        &self.prefix
    }

    pub(super) fn rustup_home(&self) -> &Path {
        &self.rustup_home
    }
}

#[derive(Debug, Args)]
pub(super) struct ListArgs {
    #[arg(long)]
    profile: Option<String>,
}

impl ListArgs {
    pub(super) fn profile(&self) -> Option<&str> {
        self.profile.as_deref()
    }
}

#[derive(Debug, Subcommand)]
pub(super) enum LockCommand {
    Check,
    Update(UpdateArgs),
}

#[derive(Debug, Subcommand)]
pub(super) enum Command {
    Validate,
    Lock {
        #[command(subcommand)]
        command: LockCommand,
    },
    Install(InstallArgs),
    Verify(VerifyArgs),
    List(ListArgs),
}

#[derive(Debug, Parser)]
#[command(
    name = "rust-tool",
    version,
    about = "Manage locked Rust tools and toolchains"
)]
pub(super) struct Cli {
    #[arg(long, global = true, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    #[arg(long, global = true, default_value = DEFAULT_LOCK)]
    lock: PathBuf,
    #[command(subcommand)]
    command: Command,
}

impl Cli {
    pub(super) fn config_path(&self) -> &Path {
        &self.config
    }

    pub(super) fn lock_path(&self) -> &Path {
        &self.lock
    }

    pub(super) fn command(self) -> Command {
        self.command
    }
}
