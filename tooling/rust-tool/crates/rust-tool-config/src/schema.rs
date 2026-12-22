use std::{
    collections::BTreeMap,
    fmt::{Display, Formatter, Result as FmtResult},
    str::FromStr,
};

use rust_tool_model::{
    ArtifactTriple, CommandId, HostTriple, Libc, ProfileId, SemverVersion, TargetTriple, ToolId,
    ToolchainId,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as SerdeDeError};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolKind {
    GithubRelease,
    CargoPrebuilt,
    RustupDist,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolutionStrategy {
    CrateMetadata,
    QuickInstall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolchainTrack {
    Stable,
    Nightly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolchainComponent {
    Clippy,
    Miri,
    RustSrc,
    Rustfmt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VersionParser {
    SemverToken,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VersionPolicy {
    LatestStable,
    Exact(SemverVersion),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct VersionProbe {
    argv: Vec<String>,
    parser: VersionParser,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct BinstallOverrides {
    pkg_url: Option<String>,
    pkg_fmt: Option<String>,
    bin_dir: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct ToolchainConfig {
    track: ToolchainTrack,
    #[serde(default)]
    components: Vec<ToolchainComponent>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct ProfileConfig {
    toolchains: Vec<ToolchainId>,
    #[serde(default)]
    rust_targets: Vec<TargetTriple>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct ToolConfig {
    kind: ToolKind,
    repository: Option<String>,
    #[serde(rename = "crate")]
    crate_name: Option<String>,
    version: VersionPolicy,
    commands: Vec<CommandId>,
    profiles: Vec<ProfileId>,
    targets: Vec<ArtifactTriple>,
    artifact_libc: Option<Libc>,
    strategies: Option<Vec<ResolutionStrategy>>,
    #[serde(default)]
    allow_source_build: bool,
    binstall: Option<BinstallOverrides>,
    version_probe: VersionProbe,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct RawConfig {
    schema_version: u32,
    binstall_metadata_version: SemverVersion,
    #[serde(default = "default_download_concurrency")]
    download_concurrency: usize,
    supported_hosts: Vec<HostTriple>,
    toolchains: BTreeMap<ToolchainId, ToolchainConfig>,
    profiles: BTreeMap<ProfileId, ProfileConfig>,
    tools: BTreeMap<ToolId, ToolConfig>,
}

fn default_download_concurrency() -> usize {
    10
}

impl VersionPolicy {
    pub(crate) fn is_latest_stable(&self) -> bool {
        matches!(self, Self::LatestStable)
    }
}

impl Display for VersionPolicy {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        match self {
            Self::LatestStable => formatter.write_str("latest-stable"),
            Self::Exact(version) => write!(formatter, "{version}"),
        }
    }
}

impl Serialize for VersionPolicy {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for VersionPolicy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        if value == "latest-stable" {
            return Ok(Self::LatestStable);
        }
        SemverVersion::from_str(&value)
            .map(Self::Exact)
            .map_err(D::Error::custom)
    }
}

impl VersionProbe {
    pub fn argv(&self) -> &[String] {
        &self.argv
    }

    pub fn parser(&self) -> VersionParser {
        self.parser
    }

    pub(crate) fn command(&self) -> Option<&str> {
        self.argv.first().map(String::as_str)
    }

    pub(crate) fn arguments(&self) -> &[String] {
        &self.argv
    }
}

impl BinstallOverrides {
    pub fn pkg_url(&self) -> Option<&str> {
        self.pkg_url.as_deref()
    }

    pub fn pkg_fmt(&self) -> Option<&str> {
        self.pkg_fmt.as_deref()
    }

    pub fn bin_dir(&self) -> Option<&str> {
        self.bin_dir.as_deref()
    }
}

impl ToolchainConfig {
    pub fn track(&self) -> ToolchainTrack {
        self.track
    }

    pub fn components(&self) -> &[ToolchainComponent] {
        &self.components
    }
}

impl ProfileConfig {
    pub fn toolchains(&self) -> &[ToolchainId] {
        &self.toolchains
    }

    pub fn rust_targets(&self) -> &[TargetTriple] {
        &self.rust_targets
    }
}

impl ToolConfig {
    pub fn kind(&self) -> ToolKind {
        self.kind
    }

    pub fn repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }

    pub fn crate_name(&self) -> Option<&str> {
        self.crate_name.as_deref()
    }

    pub fn version(&self) -> &VersionPolicy {
        &self.version
    }

    pub fn commands(&self) -> &[CommandId] {
        &self.commands
    }

    pub fn profiles(&self) -> &[ProfileId] {
        &self.profiles
    }

    pub fn targets(&self) -> &[ArtifactTriple] {
        &self.targets
    }

    pub fn artifact_libc(&self) -> Option<Libc> {
        self.artifact_libc
    }

    pub fn strategies(&self) -> Option<&[ResolutionStrategy]> {
        self.strategies.as_deref()
    }

    pub fn allows_source_build(&self) -> bool {
        self.allow_source_build
    }

    pub fn binstall(&self) -> Option<&BinstallOverrides> {
        self.binstall.as_ref()
    }

    pub fn version_probe(&self) -> &VersionProbe {
        &self.version_probe
    }

    pub(crate) fn source_build_enabled(&self) -> bool {
        self.allow_source_build
    }
}

impl RawConfig {
    pub(crate) fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub(crate) fn binstall_metadata_version(&self) -> &SemverVersion {
        &self.binstall_metadata_version
    }

    pub(crate) fn download_concurrency(&self) -> usize {
        self.download_concurrency
    }

    pub(crate) fn supported_hosts(&self) -> &[HostTriple] {
        &self.supported_hosts
    }

    pub(crate) fn toolchains(&self) -> &BTreeMap<ToolchainId, ToolchainConfig> {
        &self.toolchains
    }

    pub(crate) fn profiles(&self) -> &BTreeMap<ProfileId, ProfileConfig> {
        &self.profiles
    }

    pub(crate) fn tools(&self) -> &BTreeMap<ToolId, ToolConfig> {
        &self.tools
    }
}
