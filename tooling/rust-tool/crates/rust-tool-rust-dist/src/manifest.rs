use std::{collections::BTreeMap, str::FromStr};

use rust_tool_model::{HostTriple, SemverVersion, TargetTriple, ToolchainComponent};
use serde::Deserialize;
use toml::{Value, from_str, to_string};

use crate::{
    LockedDistArtifact, RustDistArchiveFormat, RustDistError, RustDistPlan,
    plan::{RustDistPlanner, SelectedArchive},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(crate) struct ManifestComponentReference {
    pub(crate) pkg: String,
    pub(crate) target: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(crate) struct ManifestPackageTarget {
    pub(crate) available: Option<bool>,
    pub(crate) url: Option<String>,
    pub(crate) hash: Option<String>,
    #[serde(rename = "xz_url")]
    pub(crate) xz_url: Option<String>,
    #[serde(rename = "xz_hash")]
    pub(crate) xz_hash: Option<String>,
    #[serde(rename = "zst_url")]
    pub(crate) zst_url: Option<String>,
    #[serde(rename = "zst_hash")]
    pub(crate) zst_hash: Option<String>,
    #[serde(default)]
    pub(crate) components: Vec<ManifestComponentReference>,
    #[serde(default)]
    pub(crate) extensions: Vec<ManifestComponentReference>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub(crate) struct ManifestPackage {
    pub(crate) version: Option<String>,
    #[serde(default)]
    pub(crate) target: BTreeMap<String, ManifestPackageTarget>,
}

#[derive(Deserialize)]
struct RawManifest {
    #[serde(rename = "manifest-version")]
    manifest_version: Option<String>,
    date: String,
    pkg: BTreeMap<String, ManifestPackage>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RustDistManifest {
    date: String,
    compiler_version: String,
    packages: BTreeMap<String, ManifestPackage>,
    document: Value,
}

impl RustDistManifest {
    pub fn from_toml(source: &str) -> Result<Self, RustDistError> {
        let document = from_str::<Value>(source).map_err(|error| RustDistError::ManifestParse {
            reason: error.to_string(),
        })?;
        let raw =
            from_str::<RawManifest>(source).map_err(|error| RustDistError::ManifestParse {
                reason: error.to_string(),
            })?;
        let manifest_version = raw
            .manifest_version
            .as_deref()
            .ok_or(RustDistError::MissingManifestVersion)?;
        if manifest_version != "2" {
            return Err(RustDistError::UnsupportedManifestVersion {
                version: manifest_version.to_owned(),
            });
        }
        Self::validate_date(&raw.date)?;
        let rustc = raw
            .pkg
            .get("rustc")
            .ok_or_else(|| RustDistError::MissingPackage {
                package: "rustc".to_owned(),
            })?;
        let raw_version =
            rustc
                .version
                .as_deref()
                .ok_or_else(|| RustDistError::MissingVersion {
                    package: "rustc".to_owned(),
                })?;
        let compiler_version = Self::parse_compiler_version(raw_version)?;
        Ok(Self {
            date: raw.date,
            compiler_version,
            packages: raw.pkg,
            document,
        })
    }

    pub fn date(&self) -> &str {
        &self.date
    }

    pub fn compiler_version(&self) -> &str {
        &self.compiler_version
    }

    pub fn resolve_for(
        &self,
        host: &HostTriple,
        extensions: &[ToolchainComponent],
        rust_targets: &[TargetTriple],
    ) -> Result<RustDistPlan, RustDistError> {
        RustDistPlanner::resolve(self, host, extensions, rust_targets)
    }

    pub(crate) fn packages(&self) -> &BTreeMap<String, ManifestPackage> {
        &self.packages
    }

    pub fn effective_toml(
        &self,
        host: &str,
        locked_artifacts: &[LockedDistArtifact],
    ) -> Result<String, RustDistError> {
        let selected = self.validate_locked_artifacts(locked_artifacts)?;
        let mut effective = self.document.clone();
        let packages = effective
            .as_table_mut()
            .and_then(|root| root.get_mut("pkg"))
            .and_then(Value::as_table_mut)
            .ok_or_else(|| Self::invalid_effective_manifest("pkg table is missing"))?;
        for (package_name, package_value) in packages {
            let Some(targets) = package_value
                .as_table_mut()
                .and_then(|package| package.get_mut("target"))
                .and_then(Value::as_table_mut)
            else {
                continue;
            };
            for (target_name, target_value) in targets {
                let Some(target) = target_value.as_table_mut() else {
                    continue;
                };
                let is_rust_host = package_name == "rust" && target_name == host;
                for key in ["zst_url", "zst_hash", "xz_url", "xz_hash", "url", "hash"] {
                    target.remove(key);
                }
                target.insert("available".to_owned(), Value::Boolean(is_rust_host));
                if let Some(archive) = selected.get(&(package_name.clone(), target_name.clone())) {
                    target.insert("available".to_owned(), Value::Boolean(true));
                    let (url_key, hash_key) = match archive.format {
                        RustDistArchiveFormat::TarZst => ("zst_url", "zst_hash"),
                        RustDistArchiveFormat::TarXz => ("xz_url", "xz_hash"),
                        RustDistArchiveFormat::TarGz => ("url", "hash"),
                    };
                    target.insert(url_key.to_owned(), Value::String(archive.url.clone()));
                    target.insert(hash_key.to_owned(), Value::String(archive.digest.clone()));
                }
            }
        }
        to_string(&effective).map_err(|error| Self::invalid_effective_manifest(&error.to_string()))
    }

    pub fn semantically_matches(&self, other: &Self) -> bool {
        Self::semantic_projection(&self.document) == Self::semantic_projection(&other.document)
    }

    fn validate_locked_artifacts(
        &self,
        locked_artifacts: &[LockedDistArtifact],
    ) -> Result<BTreeMap<(String, String), SelectedArchive>, RustDistError> {
        let mut selected = BTreeMap::new();
        for locked in locked_artifacts {
            let record = self
                .packages
                .get(locked.package())
                .and_then(|package| package.target.get(locked.target()))
                .ok_or_else(|| RustDistError::MissingTarget {
                    package: locked.package().to_owned(),
                    target: locked.target().to_owned(),
                })?;
            let archive =
                RustDistPlanner::selected_archive(locked.package(), locked.target(), record)?;
            if archive.url != locked.url() || archive.digest != locked.sha256().as_str() {
                return Err(RustDistError::LockedArtifactMismatch {
                    package: locked.package().to_owned(),
                    target: locked.target().to_owned(),
                    locked_url: locked.url().to_owned(),
                    manifest_url: archive.url,
                });
            }
            let key = (locked.package().to_owned(), locked.target().to_owned());
            if selected.insert(key.clone(), archive).is_some() {
                return Err(RustDistError::LockedArtifactMismatch {
                    package: key.0,
                    target: key.1,
                    locked_url: locked.url().to_owned(),
                    manifest_url: "duplicate lock entry".to_owned(),
                });
            }
        }
        Ok(selected)
    }

    fn semantic_projection(document: &Value) -> Value {
        let mut projection = document.clone();
        let Some(root) = projection.as_table_mut() else {
            return projection;
        };
        root.retain(|key, _| {
            matches!(
                key,
                "manifest-version" | "date" | "pkg" | "renames" | "profiles"
            )
        });
        if let Some(packages) = root.get_mut("pkg").and_then(Value::as_table_mut) {
            packages.retain(|_, package| {
                if let Some(package) = package.as_table_mut() {
                    package.retain(|key, _| matches!(key, "version" | "target"));
                    if let Some(targets) = package.get_mut("target").and_then(Value::as_table_mut) {
                        targets.retain(|_, target| {
                            if let Some(target) = target.as_table_mut() {
                                let available = [
                                    ("zst_url", "zst_hash"),
                                    ("xz_url", "xz_hash"),
                                    ("url", "hash"),
                                ]
                                .iter()
                                .any(|(url, hash)| {
                                    target.get(*url).is_some_and(Value::is_str)
                                        && target.get(*hash).is_some_and(Value::is_str)
                                });
                                target.insert("available".to_owned(), Value::Boolean(available));
                                target
                                    .entry("components".to_owned())
                                    .or_insert_with(|| Value::Array(Vec::new()));
                                target
                                    .entry("extensions".to_owned())
                                    .or_insert_with(|| Value::Array(Vec::new()));
                                for relation in ["components", "extensions"] {
                                    if let Some(Value::Array(references)) = target.get_mut(relation)
                                    {
                                        for reference in references {
                                            if let Some(reference) = reference.as_table_mut() {
                                                reference.remove("is_extension");
                                            }
                                        }
                                    }
                                }
                                target.retain(|key, _| {
                                    matches!(
                                        key,
                                        "available"
                                            | "url"
                                            | "hash"
                                            | "xz_url"
                                            | "xz_hash"
                                            | "zst_url"
                                            | "zst_hash"
                                            | "components"
                                            | "extensions"
                                    )
                                });
                            }
                            true
                        });
                    }
                }
                true
            });
        }
        projection
    }

    fn invalid_effective_manifest(reason: &str) -> RustDistError {
        RustDistError::ManifestParse {
            reason: format!("could not construct effective manifest: {reason}"),
        }
    }

    fn parse_compiler_version(value: &str) -> Result<String, RustDistError> {
        let version = value.split_whitespace().next().unwrap_or_default();
        let parsed = SemverVersion::from_str(version).map_err(|reason| {
            RustDistError::InvalidCompilerVersion {
                version: value.to_owned(),
                reason,
            }
        })?;
        Ok(parsed.to_string())
    }

    fn validate_date(value: &str) -> Result<(), RustDistError> {
        let bytes = value.as_bytes();
        let has_shape = bytes.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit());
        if !has_shape {
            return Err(RustDistError::InvalidDate {
                date: value.to_owned(),
            });
        }
        let year = Self::parse_date_part(value, 0, 4);
        let month = Self::parse_date_part(value, 5, 7);
        let day = Self::parse_date_part(value, 8, 10);
        let days_in_month = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if year.is_multiple_of(4)
                && (!year.is_multiple_of(100) || year.is_multiple_of(400)) =>
            {
                29
            }
            2 => 28,
            _ => 0,
        };
        if day == 0 || day > days_in_month {
            return Err(RustDistError::InvalidDate {
                date: value.to_owned(),
            });
        }
        Ok(())
    }

    fn parse_date_part(value: &str, start: usize, end: usize) -> u32 {
        value[start..end].parse::<u32>().unwrap_or_default()
    }
}
