use thiserror::Error;

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum RustDistError {
    #[error("failed to parse Rust distribution manifest: {reason}")]
    ManifestParse { reason: String },
    #[error("Rust distribution manifest does not declare a manifest-version")]
    MissingManifestVersion,
    #[error("Rust distribution manifest version `{version}` is unsupported; expected `2`")]
    UnsupportedManifestVersion { version: String },
    #[error("Rust distribution manifest date `{date}` is invalid")]
    InvalidDate { date: String },
    #[error("Rust distribution manifest does not contain package `{package}`")]
    MissingPackage { package: String },
    #[error("Rust distribution package `{package}` has no record for target `{target}`")]
    MissingTarget { package: String, target: String },
    #[error("Rust distribution package `{package}` is unavailable for target `{target}`")]
    Unavailable { package: String, target: String },
    #[error("Rust distribution host `{host}` does not declare component `{package}`")]
    ComponentNotDeclared { package: String, host: String },
    #[error("Rust distribution host `{host}` has ambiguous declarations for component `{package}`")]
    AmbiguousComponentReference { package: String, host: String },
    #[error(
        "Rust distribution host `{host}` declares component `{package}` for target `{declared_target}`"
    )]
    ComponentTargetMismatch {
        package: String,
        host: String,
        declared_target: String,
    },
    #[error("Rust distribution package `{package}` has no version")]
    MissingVersion { package: String },
    #[error("Rust compiler version `{version}` is invalid: {reason}")]
    InvalidCompilerVersion { version: String, reason: String },
    #[error("Rust distribution package `{package}` for target `{target}` has no download URL")]
    MissingUrl { package: String, target: String },
    #[error("Rust distribution package `{package}` for target `{target}` has invalid URL `{url}`")]
    InvalidUrl {
        package: String,
        target: String,
        url: String,
    },
    #[error("Rust distribution URL must use HTTPS: `{url}`")]
    InsecureUrl { url: String },
    #[error(
        "Rust distribution package `{package}` for target `{target}` has no SHA-256 for `{format}`"
    )]
    MissingChecksum {
        package: String,
        target: String,
        format: String,
    },
    #[error(
        "Rust distribution package `{package}` for target `{target}` has invalid SHA-256 `{digest}`"
    )]
    InvalidChecksum {
        package: String,
        target: String,
        digest: String,
    },
    #[error(
        "Rust distribution package `{package}` for target `{target}` uses unsupported archive URL `{url}`"
    )]
    UnsupportedArchiveFormat {
        package: String,
        target: String,
        url: String,
    },
    #[error(
        "locked Rust component `{package}` for `{target}` has URL `{locked_url}`, but the manifest selects `{manifest_url}`"
    )]
    LockedArtifactMismatch {
        package: String,
        target: String,
        locked_url: String,
        manifest_url: String,
    },
    #[error(
        "SHA-256 mismatch for Rust component `{package}` ({target}): expected {expected}, got {actual}"
    )]
    ChecksumMismatch {
        package: String,
        target: String,
        expected: String,
        actual: String,
    },
    #[error("failed to read Rust component `{package}` ({target}) while hashing: {reason}")]
    ChecksumReadFailure {
        package: String,
        target: String,
        reason: String,
    },
}
