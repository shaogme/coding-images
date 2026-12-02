use std::{
    collections::BTreeMap,
    fmt::{Display, Formatter, Result as FmtResult},
    str::FromStr,
};

use semver::Version;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as SerdeDeError};
use thiserror::Error;

use crate::{
    identifier::{CommandId, ProfileId, ToolId, ToolchainId},
    target::{ArtifactTriple, HostTriple, TargetTriple},
};

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum Sha256DigestError {
    #[error("SHA-256 digest must contain exactly 64 lowercase hexadecimal characters")]
    InvalidFormat,
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum ArchivePathError {
    #[error("archive path cannot be empty")]
    Empty,
    #[error("archive path `{value}` must be a normalized relative POSIX path")]
    Unsafe { value: String },
}

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct SemverVersion(Version);

impl SemverVersion {
    pub fn new(version: Version) -> Self {
        Self(version)
    }

    pub fn version(&self) -> &Version {
        &self.0
    }
}

impl Display for SemverVersion {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(formatter, "{}", self.0)
    }
}

impl FromStr for SemverVersion {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Version::parse(value)
            .map(Self::new)
            .map_err(|error| error.to_string())
    }
}

impl Serialize for SemverVersion {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for SemverVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Sha256Digest(String);

impl Sha256Digest {
    pub fn new(value: impl Into<String>) -> Result<Self, Sha256DigestError> {
        let value = value.into();
        let is_valid = value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if is_valid {
            Ok(Self(value))
        } else {
            Err(Sha256DigestError::InvalidFormat)
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for Sha256Digest {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Sha256Digest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ArchivePath(String);

impl ArchivePath {
    pub fn new(value: impl Into<String>) -> Result<Self, ArchivePathError> {
        let value = value.into();
        if value.is_empty() {
            return Err(ArchivePathError::Empty);
        }
        let has_unsafe_component = value.starts_with('/')
            || value.contains('\\')
            || value.contains(':')
            || value.chars().any(char::is_control)
            || value
                .split('/')
                .any(|component| component.is_empty() || component == "." || component == "..");
        if has_unsafe_component {
            return Err(ArchivePathError::Unsafe { value });
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Display for ArchivePath {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ArchivePath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(D::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ArchiveFormat {
    #[serde(rename = "raw")]
    Raw,
    #[serde(rename = "tar.gz")]
    TarGz,
    #[serde(rename = "tar.xz")]
    TarXz,
    #[serde(rename = "txz")]
    Txz,
    #[serde(rename = "zip")]
    Zip,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolutionSource {
    CrateMetadata,
    QuickInstall,
    GithubRelease,
    RustupDist,
    RustDist,
    CustomOverride,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub target: ArtifactTriple,
    pub version: SemverVersion,
    pub url: String,
    pub sha256: Sha256Digest,
    pub format: ArchiveFormat,
    pub source: ResolutionSource,
    pub binaries: BTreeMap<CommandId, ArchivePath>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolchainComponent {
    Rustc,
    Cargo,
    RustStd,
    Clippy,
    Miri,
    RustSrc,
    Rustfmt,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProfilePlan {
    pub profile: ProfileId,
    pub host: HostTriple,
    pub tools: Vec<ToolId>,
    pub toolchains: Vec<ToolchainId>,
    pub rust_targets: Vec<TargetTriple>,
}
