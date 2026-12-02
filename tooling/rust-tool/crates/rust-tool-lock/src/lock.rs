use std::{
    collections::BTreeMap,
    fmt::{Debug, Formatter, Result as FmtResult},
    fs::{File, Permissions},
    io::{self, Read, Write},
    marker::PhantomData,
    path::{Path, PathBuf},
};

use hex::encode;
use rust_tool_config::Config;
use rust_tool_model::{HostTriple, ToolId, ToolchainId};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error as DeError, MapAccess, Visitor},
};
use serde_json::{Error as JsonError, from_str, to_string_pretty};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::{
    schema::{ToolLock, ToolchainLock},
    validation::{LockValidationInput, LockValidator},
};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

const LOCK_SCHEMA_VERSION: u32 = 4;

#[derive(Debug, Error)]
pub enum LockError {
    #[error("failed to parse rust-tool lock JSON: {0}")]
    Parse(JsonError),
    #[error("failed to serialize rust-tool lock JSON: {0}")]
    Serialize(#[from] JsonError),
    #[error("invalid lock at `{path}`: {message}")]
    Invalid { path: String, message: String },
    #[error("I/O error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Lockfile {
    schema_version: u32,
    config_digest: String,
    generated_at: String,
    host_targets: Vec<HostTriple>,
    #[serde(deserialize_with = "deserialize_unique_map")]
    toolchains: BTreeMap<ToolchainId, ToolchainLock>,
    #[serde(deserialize_with = "deserialize_unique_map")]
    tools: BTreeMap<ToolId, ToolLock>,
}

struct UniqueMapVisitor<Key, Value>(PhantomData<(Key, Value)>);

impl<'de, Key, Value> Visitor<'de> for UniqueMapVisitor<Key, Value>
where
    Key: Deserialize<'de> + Debug + Ord,
    Value: Deserialize<'de>,
{
    type Value = BTreeMap<Key, Value>;

    fn expecting(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        formatter.write_str("a map without duplicate keys")
    }

    fn visit_map<Access>(self, mut access: Access) -> Result<Self::Value, Access::Error>
    where
        Access: MapAccess<'de>,
    {
        let mut entries = BTreeMap::new();
        while let Some((key, value)) = access.next_entry()? {
            if entries.contains_key(&key) {
                return Err(Access::Error::custom(format!("duplicate map key {key:?}")));
            }
            entries.insert(key, value);
        }
        Ok(entries)
    }
}

fn deserialize_unique_map<'de, DeserializerType, Key, Value>(
    deserializer: DeserializerType,
) -> Result<BTreeMap<Key, Value>, DeserializerType::Error>
where
    DeserializerType: Deserializer<'de>,
    Key: Deserialize<'de> + Debug + Ord,
    Value: Deserialize<'de>,
{
    deserializer.deserialize_map(UniqueMapVisitor(PhantomData))
}

impl LockError {
    pub(crate) fn invalid(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Invalid {
            path: path.into(),
            message: message.into(),
        }
    }

    fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

impl Lockfile {
    pub fn new(
        config: &Config,
        generated_at: impl Into<String>,
        toolchains: BTreeMap<ToolchainId, ToolchainLock>,
        tools: BTreeMap<ToolId, ToolLock>,
    ) -> Self {
        let mut host_targets = config.supported_hosts().to_vec();
        host_targets.sort_by_key(ToString::to_string);
        Self {
            schema_version: LOCK_SCHEMA_VERSION,
            config_digest: Self::digest_for_config(config),
            generated_at: generated_at.into(),
            host_targets,
            toolchains,
            tools,
        }
    }

    pub fn from_json(source: &str) -> Result<Self, LockError> {
        let mut lock = from_str::<Self>(source).map_err(LockError::Parse)?;
        lock.host_targets.sort_by_key(ToString::to_string);
        LockValidator::validate_metadata(&lock.validation_input())?;
        Ok(lock)
    }

    pub fn read(path: impl AsRef<Path>) -> Result<Self, LockError> {
        let path = path.as_ref();
        let mut source = String::new();
        File::open(path)
            .and_then(|mut file| file.read_to_string(&mut source))
            .map_err(|error| LockError::io(path, error))?;
        Self::from_json(&source).map_err(|error| match error {
            LockError::Io { .. } => error,
            other => LockError::invalid(path.display().to_string(), other.to_string()),
        })
    }

    pub fn validate(&self, config: &Config) -> Result<(), LockError> {
        LockValidator::validate(
            self.validation_input(),
            config,
            &Self::digest_for_config(config),
        )
    }

    pub fn digest_for_config(config: &Config) -> String {
        let mut digest = Sha256::new();
        digest.update(config.canonical_toml().as_bytes());
        format!("sha256:{}", encode(digest.finalize()))
    }

    pub fn to_json(&self) -> Result<String, LockError> {
        let mut json = to_string_pretty(self).map_err(LockError::Serialize)?;
        json.push('\n');
        Ok(json)
    }

    pub fn write_atomic(&self, path: impl AsRef<Path>) -> Result<(), LockError> {
        let path = path.as_ref();
        let parent = path
            .parent()
            .filter(|directory| !directory.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut temporary =
            NamedTempFile::new_in(parent).map_err(|error| LockError::io(parent, error))?;
        let json = self.to_json()?;
        temporary
            .write_all(json.as_bytes())
            .map_err(|error| LockError::io(temporary.path(), error))?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| LockError::io(temporary.path(), error))?;

        #[cfg(unix)]
        temporary
            .as_file()
            .set_permissions(Permissions::from_mode(0o644))
            .map_err(|error| LockError::io(temporary.path(), error))?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|error| LockError::io(temporary.path(), error))?;

        temporary
            .persist(path)
            .map_err(|error| LockError::io(path, error.error))?;
        Ok(())
    }

    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub fn config_digest(&self) -> &str {
        &self.config_digest
    }

    pub fn generated_at(&self) -> &str {
        &self.generated_at
    }

    pub fn host_targets(&self) -> &[HostTriple] {
        &self.host_targets
    }

    pub fn toolchains(&self) -> &BTreeMap<ToolchainId, ToolchainLock> {
        &self.toolchains
    }

    pub fn tools(&self) -> &BTreeMap<ToolId, ToolLock> {
        &self.tools
    }

    fn validation_input(&self) -> LockValidationInput<'_> {
        LockValidationInput {
            schema_version: self.schema_version,
            config_digest: &self.config_digest,
            generated_at: &self.generated_at,
            host_targets: &self.host_targets,
            toolchains: &self.toolchains,
            tools: &self.tools,
        }
    }
}
