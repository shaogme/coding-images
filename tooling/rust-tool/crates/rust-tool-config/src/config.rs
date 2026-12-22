use std::collections::BTreeMap;

use rust_tool_model::{HostTriple, ProfileId, ProfilePlan, SemverVersion, ToolId, ToolchainId};
use thiserror::Error;
use toml::{de::Error as TomlDeError, from_str, ser::Error as TomlSerError, to_string};

use crate::{ProfileConfig, ToolConfig, ToolchainConfig, schema::RawConfig, validation::Validator};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to parse rust-tool config TOML: {0}")]
    Parse(#[from] TomlDeError),
    #[error("failed to normalize rust-tool config: {0}")]
    Serialize(#[from] TomlSerError),
    #[error("invalid config at `{path}`: {message}")]
    Invalid { path: String, message: String },
    #[error("host `{host}` is not listed in supported-hosts")]
    UnsupportedHost { host: HostTriple },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    raw: RawConfig,
    canonical_toml: String,
}

impl ConfigError {
    pub(crate) fn invalid(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Invalid {
            path: path.into(),
            message: message.into(),
        }
    }
}

impl Config {
    pub fn from_toml(source: &str) -> Result<Self, ConfigError> {
        let raw = from_str::<RawConfig>(source)?;
        Validator::validate(&raw)?;
        let canonical_toml = to_string(&raw)?;
        Ok(Self {
            raw,
            canonical_toml,
        })
    }

    pub fn canonical_toml(&self) -> &str {
        &self.canonical_toml
    }

    pub fn binstall_metadata_version(&self) -> &SemverVersion {
        self.raw.binstall_metadata_version()
    }

    pub fn supported_hosts(&self) -> &[HostTriple] {
        self.raw.supported_hosts()
    }

    pub fn download_concurrency(&self) -> usize {
        self.raw.download_concurrency()
    }

    pub fn toolchains(&self) -> &BTreeMap<ToolchainId, ToolchainConfig> {
        self.raw.toolchains()
    }

    pub fn profiles(&self) -> &BTreeMap<ProfileId, ProfileConfig> {
        self.raw.profiles()
    }

    pub fn tools(&self) -> &BTreeMap<ToolId, ToolConfig> {
        self.raw.tools()
    }

    pub fn profile_plan(
        &self,
        profile_id: &ProfileId,
        host: &HostTriple,
    ) -> Result<ProfilePlan, ConfigError> {
        if !self.raw.supported_hosts().contains(host) {
            return Err(ConfigError::UnsupportedHost { host: host.clone() });
        }

        let Some(profile) = self.raw.profiles().get(profile_id) else {
            return Err(ConfigError::invalid(
                "profile",
                format!("unknown profile `{profile_id}`"),
            ));
        };
        let tools = self
            .raw
            .tools()
            .iter()
            .filter(|(_, tool)| tool.profiles().contains(profile_id))
            .map(|(tool_id, _)| tool_id.clone())
            .collect();

        Ok(ProfilePlan {
            profile: profile_id.clone(),
            host: host.clone(),
            tools,
            toolchains: profile.toolchains().to_vec(),
            rust_targets: profile.rust_targets().to_vec(),
        })
    }
}
