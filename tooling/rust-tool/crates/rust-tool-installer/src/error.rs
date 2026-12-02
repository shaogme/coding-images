use std::{
    io::{Error as IoError, ErrorKind},
    path::PathBuf,
};

use rust_tool_config::ConfigError;
use rust_tool_lock::LockError;
use rust_tool_model::TargetTripleError;
use rust_tool_net::NetError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum InstallerError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Http(#[from] NetError),
    #[error(transparent)]
    Target(#[from] TargetTripleError),
    #[error("I/O error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: IoError,
    },
    #[error("artifact `{url}` has SHA-256 {actual}, expected {expected}")]
    ChecksumMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    #[error("artifact `{url}` is empty")]
    EmptyArtifact { url: String },
    #[error("unsupported or unsafe archive entry `{path}`: {reason}")]
    UnsafeArchiveEntry { path: String, reason: String },
    #[error("archive `{archive}` does not contain declared command `{command}` at `{path}`")]
    MissingBinary {
        archive: String,
        command: String,
        path: String,
    },
    #[error("archive `{archive}` uses unsupported compression method `{method}`")]
    UnsupportedCompression { archive: String, method: String },
    #[error("command `{command}` conflicts with another profile command")]
    CommandCollision { command: String },
    #[error("profile `{profile}` has no locked artifact for target `{target}`")]
    MissingArtifact { profile: String, target: String },
    #[error("profile plan does not match config profile `{profile}` for host `{host}`")]
    PlanMismatch { profile: String, host: String },
    #[error("installation prefix `{prefix}` must be absolute")]
    InvalidPrefix { prefix: PathBuf },
    #[error("unsafe Rustup home `{path}`: {reason}")]
    UnsafeRustupHome { path: PathBuf, reason: String },
    #[error("toolchain `{toolchain}` has no lock entry for host `{host}`")]
    MissingToolchainHost { toolchain: String, host: String },
    #[error("toolchain `{toolchain}` has no lock entry for Rust target `{target}`")]
    MissingToolchainTarget { toolchain: String, target: String },
    #[error("toolchain `{toolchain}` is missing locked component `{component}`")]
    MissingComponent {
        toolchain: String,
        component: String,
    },
    #[error("external command `{program}` failed with status {status}: {stderr}")]
    CommandFailed {
        program: String,
        status: String,
        stderr: String,
    },
    #[error("verification failed for `{command}`: {message}")]
    Verification { command: String, message: String },
    #[error("installed command path `{path}` is owned by another installer")]
    ForeignCommandPath { path: PathBuf },
    #[error("the rust-tool installer requires a Unix host for atomic command publication")]
    UnsupportedPlatform,
    #[error("failed to calculate a release identifier")]
    ReleaseIdentifier,
    #[error("blocking installer task failed: {message}")]
    BlockingTask { message: String },
}

impl InstallerError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: IoError) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    pub(crate) fn is_cross_device(&self) -> bool {
        matches!(
            self,
            Self::Io { source, .. } if source.kind() == ErrorKind::CrossesDevices
        )
    }
}
