mod candidates;
mod manifest;
mod metadata;
mod template;

pub use candidates::{BinaryLocator, GithubRelease, PackageCandidate, QuickInstall};
pub use manifest::CrateManifest;
pub use metadata::{
    BinstallMetadata, BinstallOverrideSet, BinstallResolutionContext, BinstallStrategy,
};

use std::io::Error as IoError;

use rust_tool_model::ArchivePathError;
use thiserror::Error;
use toml::de::Error as TomlDeError;

#[derive(Debug, Error)]
pub enum BinstallError {
    #[error("failed to parse Cargo.toml: {0}")]
    Manifest(#[from] TomlDeError),
    #[error("crate version `{value}` is invalid: {reason}")]
    InvalidVersion { value: String, reason: String },
    #[error("crate archive is invalid: {reason}")]
    InvalidArchive { reason: String },
    #[error("crate archive Cargo.toml exceeds the {limit}-byte metadata limit")]
    ManifestTooLarge { limit: u64 },
    #[error("crate archive contains more than one root Cargo.toml")]
    MultipleManifests,
    #[error("crate archive does not contain a root Cargo.toml")]
    MissingManifest,
    #[error("unsupported binstall metadata field `{field}`")]
    UnsupportedField { field: String },
    #[error(
        "unsupported prebuilt strategy `{value}`; only crate-metadata and quick-install are supported"
    )]
    UnsupportedStrategy { value: String },
    #[error("unsupported binstall package format `{value}`")]
    UnsupportedFormat { value: String },
    #[error("unknown template variable `{{{name}}}`")]
    UnknownTemplateVariable { name: String },
    #[error("template `{template}` is malformed: {reason}")]
    InvalidTemplate { template: String, reason: String },
    #[error("template variable `{name}` has no value for crate `{crate_name}`")]
    MissingTemplateValue { name: String, crate_name: String },
    #[error("target `{target}` has no built-in Rust target metadata for cfg matching")]
    UnknownCfgTarget { target: String },
    #[error("invalid artifact target `{target}` in binstall metadata: {reason}")]
    InvalidTarget { target: String, reason: String },
    #[error("invalid cfg override `{expression}`: {reason}")]
    InvalidCfg { expression: String, reason: String },
    #[error("no supported GitHub release metadata for repository `{repository}`")]
    UnsupportedRepository { repository: String },
    #[error("crate `{crate_name}` has no repository for GitHub release resolution")]
    MissingRepository { crate_name: String },
    #[error("crate `{crate_name}` has no binaries to resolve")]
    EmptyBinaries { crate_name: String },
    #[error("crate package name `{name}` is not a safe path segment")]
    InvalidPackageName { name: String },
    #[error("invalid binary name `{name}`")]
    InvalidBinaryName { name: String },
    #[error("crate manifest declares binary `{name}` more than once")]
    DuplicateBinary { name: String },
    #[error("only HTTPS package URLs are supported: `{url}`")]
    InsecureUrl { url: String },
    #[error("invalid package URL `{url}`: {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("bin-dir cannot be used with the raw binary package format")]
    RawPackageHasBinDir,
    #[error("invalid archive binary path: {0}")]
    ArchivePath(#[from] ArchivePathError),
    #[error("I/O error while reading a crate archive: {0}")]
    Io(#[from] IoError),
}
