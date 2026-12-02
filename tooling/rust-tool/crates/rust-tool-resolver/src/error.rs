use rust_tool_binstall::BinstallError;
use rust_tool_lock::LockError;
use rust_tool_model::ArchivePathError;
use rust_tool_net::NetError;
use rust_tool_rust_dist::RustDistError;
use serde_json::Error as JsonError;
use std::io::Error as IoError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ResolverError {
    #[error(transparent)]
    Http(#[from] NetError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Binstall(#[from] BinstallError),
    #[error(transparent)]
    RustDist(#[from] RustDistError),
    #[error(transparent)]
    ArchivePath(#[from] ArchivePathError),
    #[error("failed to decode provider response: {0}")]
    Json(#[from] JsonError),
    #[error("I/O error while resolving archive: {0}")]
    Io(#[from] IoError),
    #[error("failed to inspect archive for `{url}`: {reason}")]
    ArchiveInspection { url: String, reason: String },
    #[error("archive `{url}` does not contain a binary for command `{command}`")]
    MissingBinary { url: String, command: String },
    #[error(
        "prebuilt candidate for `{tool}` at `{target}` resolves one command per artifact and cannot satisfy a multi-command tool"
    )]
    PerBinaryArtifactUnsupported { tool: String, target: String },
    #[error("background archive inspection failed: {reason}")]
    BackgroundInspection { reason: String },
    #[error("provider `{provider}` returned no stable version for `{package}`")]
    NoStableVersion { provider: String, package: String },
    #[error("provider `{provider}` has more than the supported release page limit for `{package}`")]
    PaginationLimit { provider: String, package: String },
    #[error("configured version `{version}` is unavailable or yanked for `{package}`")]
    VersionUnavailable { package: String, version: String },
    #[error(
        "crate archive checksum mismatch for `{crate_name}` {version}: expected {expected}, got {actual}"
    )]
    CrateChecksumMismatch {
        crate_name: String,
        version: String,
        expected: String,
        actual: String,
    },
    #[error(
        "crate archive for `{crate_name}` does not match the selected crate: expected {crate_name} {expected_version}, got {actual_name} {actual_version}"
    )]
    CrateManifestMismatch {
        crate_name: String,
        expected_version: String,
        actual_name: String,
        actual_version: String,
    },
    #[error("downloaded artifact checksum mismatch for `{url}`: expected {expected}, got {actual}")]
    ArtifactChecksumMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    #[error("downloaded artifact `{url}` is empty")]
    EmptyArtifact { url: String },
    #[error(
        "no prebuilt artifact for `{tool}` (package `{package}` version `{version}`) at target `{target}`; tried sources: {tried_sources:?}"
    )]
    NoPrebuiltArtifact {
        tool: String,
        package: String,
        version: String,
        target: String,
        tried_sources: Vec<String>,
    },
    #[error("provider metadata for `{package}` has invalid version `{version}`: {reason}")]
    InvalidVersion {
        package: String,
        version: String,
        reason: String,
    },
    #[error("provider metadata for `{package}` contains invalid SHA-256 `{digest}`")]
    InvalidDigest { package: String, digest: String },
    #[error("no configured tool supports artifact target `{target}`")]
    UnconfiguredArtifactTarget { target: String },
    #[error("tool `{tool}` is not configured")]
    UnconfiguredTool { tool: String },
    #[error("partial artifact updates require a complete, valid existing lock")]
    PartialUpdateRequiresLock,
    #[error(
        "single-target update changed `{tool}` from {locked} to {resolved}; update all artifact targets together"
    )]
    PartialVersionChanged {
        tool: String,
        locked: String,
        resolved: String,
    },
    #[error(
        "single-target update changed the release tag for `{tool}` from `{locked}` to `{resolved}`"
    )]
    PartialReleaseChanged {
        tool: String,
        locked: String,
        resolved: String,
    },
    #[error("crate checksum changed for `{tool}` without a version change")]
    CrateChecksumChanged { tool: String },
    #[error("lock check found the lockfile is out of date")]
    LockOutOfDate,
    #[error("lock check requires an existing lockfile")]
    MissingLockForCheck,
    #[error(
        "failed to resolve Rust component `{component}` for `{target}`: expected {expected}, got {actual}"
    )]
    RustComponentChecksumMismatch {
        component: String,
        target: String,
        expected: String,
        actual: String,
    },
    #[error("provider metadata did not include a usable checksum for `{package}`")]
    MissingProviderChecksum { package: String },
}
