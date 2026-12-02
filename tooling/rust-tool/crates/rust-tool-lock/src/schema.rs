use std::{
    collections::BTreeMap,
    fmt::{Debug, Formatter, Result as FmtResult},
    marker::PhantomData,
};

use rust_tool_config::ToolKind;
use rust_tool_model::{
    ArchiveFormat, ArchivePath, CommandId, ResolutionSource, SemverVersion, Sha256Digest,
};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error as DeError, MapAccess, Visitor},
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedComponent {
    pub url: String,
    pub sha256: Sha256Digest,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolchainHostLock {
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub components: BTreeMap<String, LockedComponent>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolchainLock {
    pub version: String,
    pub compiler_version: String,
    pub manifest: LockedComponent,
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub hosts: BTreeMap<String, ToolchainHostLock>,
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub targets: BTreeMap<String, ToolchainHostLock>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolArtifactLock {
    pub version: SemverVersion,
    pub url: String,
    pub sha256: Sha256Digest,
    pub format: ArchiveFormat,
    pub resolution: ResolutionSource,
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub binaries: BTreeMap<CommandId, ArchivePath>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolLock {
    pub version: SemverVersion,
    pub provider: ToolKind,
    #[serde(rename = "crate", skip_serializing_if = "Option::is_none")]
    pub crate_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crate_checksum: Option<Sha256Digest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    #[serde(deserialize_with = "deserialize_unique_map")]
    pub artifacts: BTreeMap<String, ToolArtifactLock>,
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
