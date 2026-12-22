use std::{
    collections::BTreeSet,
    io::{Cursor, Read},
    path::{Component, Path},
};

use flate2::read::GzDecoder;
use rust_tool_model::{ArchivePath, ArtifactTriple};
use semver::Version;
use serde::Deserialize;
use tar::Archive;
use toml::from_str;

use crate::{
    BinstallError,
    candidates::{PackageCandidate, QuickInstall},
    metadata::{BinstallMetadata, BinstallResolutionContext},
};

const MAX_MANIFEST_SIZE: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
struct RawBinary {
    name: String,
}

#[derive(Deserialize)]
struct RawPackageMetadata {
    binstall: Option<BinstallMetadata>,
}

#[derive(Deserialize)]
struct RawPackage {
    name: String,
    version: String,
    repository: Option<String>,
    metadata: Option<RawPackageMetadata>,
}

#[derive(Deserialize)]
struct RawCargoManifest {
    package: RawPackage,
    #[serde(default)]
    bin: Vec<RawBinary>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CrateManifest {
    name: String,
    version: Version,
    repository: Option<String>,
    binaries: Vec<String>,
    binstall: BinstallMetadata,
}

impl CrateManifest {
    pub fn from_toml(source: &str) -> Result<Self, BinstallError> {
        let raw = from_str::<RawCargoManifest>(source)?;
        Self::validate_package_name(&raw.package.name)?;
        let version = Version::parse(&raw.package.version).map_err(|error| {
            BinstallError::InvalidVersion {
                value: raw.package.version.clone(),
                reason: error.to_string(),
            }
        })?;
        let mut binaries = raw
            .bin
            .into_iter()
            .map(|binary| binary.name)
            .collect::<Vec<_>>();
        if binaries.is_empty() {
            binaries.push(raw.package.name.clone());
        }
        let mut unique_binaries = BTreeSet::new();
        for binary in &binaries {
            Self::validate_binary_name(binary)?;
            if !unique_binaries.insert(binary) {
                return Err(BinstallError::DuplicateBinary {
                    name: binary.clone(),
                });
            }
        }
        let binstall = raw
            .package
            .metadata
            .and_then(|metadata| metadata.binstall)
            .unwrap_or_default();
        Ok(Self {
            name: raw.package.name,
            version,
            repository: raw.package.repository,
            binaries,
            binstall,
        })
    }

    pub fn from_crate_archive(bytes: &[u8]) -> Result<Self, BinstallError> {
        let decoder = GzDecoder::new(Cursor::new(bytes));
        let mut archive = Archive::new(decoder);
        let mut manifest_contents = None;
        let mut manifest_root = None;
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let Some((root, is_manifest)) = Self::manifest_entry(&path) else {
                continue;
            };
            if !is_manifest {
                continue;
            }
            if manifest_contents.is_some() {
                return Err(BinstallError::MultipleManifests);
            }
            let size = entry.size();
            if size > MAX_MANIFEST_SIZE {
                return Err(BinstallError::ManifestTooLarge {
                    limit: MAX_MANIFEST_SIZE,
                });
            }
            let mut contents = Vec::with_capacity(size as usize);
            entry.read_to_end(&mut contents)?;
            if contents.len() as u64 > MAX_MANIFEST_SIZE {
                return Err(BinstallError::ManifestTooLarge {
                    limit: MAX_MANIFEST_SIZE,
                });
            }
            manifest_root = Some(root);
            manifest_contents = Some(contents);
        }
        let contents = manifest_contents.ok_or(BinstallError::MissingManifest)?;
        let root = manifest_root.ok_or(BinstallError::MissingManifest)?;
        let source =
            String::from_utf8(contents).map_err(|error| BinstallError::InvalidArchive {
                reason: format!("Cargo.toml is not UTF-8: {error}"),
            })?;
        let manifest = Self::from_toml(&source)?;
        let expected_root = format!("{}-{}", manifest.name(), manifest.version());
        if root != expected_root {
            return Err(BinstallError::InvalidArchive {
                reason: format!("manifest root `{root}` does not match package `{expected_root}`"),
            });
        }
        Ok(manifest)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn version(&self) -> &Version {
        &self.version
    }

    pub fn repository(&self) -> Option<&str> {
        self.repository.as_deref()
    }

    pub fn binaries(&self) -> &[String] {
        &self.binaries
    }

    pub fn binstall(&self) -> &BinstallMetadata {
        &self.binstall
    }

    pub fn metadata_candidates(
        &self,
        target: &ArtifactTriple,
        context: &BinstallResolutionContext,
    ) -> Result<Vec<PackageCandidate>, BinstallError> {
        self.binstall
            .candidates_for(self, target, self.binaries(), context)
    }

    pub fn metadata_candidates_for(
        &self,
        target: &ArtifactTriple,
        binaries: &[String],
        context: &BinstallResolutionContext,
    ) -> Result<Vec<PackageCandidate>, BinstallError> {
        self.binstall
            .candidates_for(self, target, binaries, context)
    }

    pub fn quickinstall_candidates(
        &self,
        target: &ArtifactTriple,
    ) -> Result<Vec<PackageCandidate>, BinstallError> {
        QuickInstall::candidates_for(self, target, self.binaries())
    }

    fn validate_binary_name(name: &str) -> Result<(), BinstallError> {
        if ArchivePath::new(name.to_owned()).is_err() || name.contains('/') {
            return Err(BinstallError::InvalidBinaryName {
                name: name.to_owned(),
            });
        }
        Ok(())
    }

    fn validate_package_name(name: &str) -> Result<(), BinstallError> {
        if ArchivePath::new(name.to_owned()).is_err() || name.contains('/') {
            return Err(BinstallError::InvalidPackageName {
                name: name.to_owned(),
            });
        }
        Ok(())
    }

    fn manifest_entry(path: &Path) -> Option<(String, bool)> {
        let components = path.components().collect::<Vec<_>>();
        if components.len() != 2 {
            return None;
        }
        let Component::Normal(root) = components[0] else {
            return None;
        };
        let Component::Normal(filename) = components[1] else {
            return None;
        };
        let root = root.to_str()?.to_owned();
        let filename = filename.to_str()?;
        Some((root, filename == "Cargo.toml"))
    }
}
