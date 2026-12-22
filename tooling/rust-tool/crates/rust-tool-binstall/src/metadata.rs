use std::{fmt, str::FromStr};

use crate::{
    BinstallError,
    candidates::{CandidateRequest, GithubRelease, PackageCandidate, PackageFormat},
    manifest::CrateManifest,
    template::TemplateRenderer,
};
use rust_tool_model::{ArtifactTriple, ResolutionSource, SemverVersion};
use serde::{
    Deserialize, Deserializer,
    de::{Error as SerdeDeError, MapAccess, Visitor},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BinstallStrategy {
    CrateMetadata,
    QuickInstall,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BinstallOverrideSet {
    pkg_url: Option<String>,
    pkg_fmt: Option<String>,
    bin_dir: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BinstallResolutionContext {
    metadata_version: SemverVersion,
    configured_overrides: BinstallOverrideSet,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TargetOverride {
    selector: String,
    pkg_url: Option<String>,
    pkg_fmt: Option<String>,
    bin_dir: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct EffectiveMetadata {
    pkg_url: Option<String>,
    pkg_fmt: Option<String>,
    bin_dir: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawTargetOverride {
    #[serde(skip)]
    selector: String,
    pkg_url: Option<String>,
    pkg_fmt: Option<String>,
    bin_dir: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct OrderedOverrides(Vec<TargetOverride>);

struct OverridesVisitor;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawBinstallMetadata {
    pkg_url: Option<String>,
    pkg_fmt: Option<String>,
    bin_dir: Option<String>,
    #[serde(default)]
    overrides: OrderedOverrides,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BinstallMetadata {
    pkg_url: Option<String>,
    pkg_fmt: Option<String>,
    bin_dir: Option<String>,
    overrides: Vec<TargetOverride>,
}

impl BinstallStrategy {
    pub fn parse(value: &str) -> Result<Self, BinstallError> {
        match value {
            "crate-metadata" => Ok(Self::CrateMetadata),
            "quick-install" => Ok(Self::QuickInstall),
            _ => Err(BinstallError::UnsupportedStrategy {
                value: value.to_owned(),
            }),
        }
    }
}

impl BinstallOverrideSet {
    pub fn new(pkg_url: Option<String>, pkg_fmt: Option<String>, bin_dir: Option<String>) -> Self {
        Self {
            pkg_url,
            pkg_fmt,
            bin_dir,
        }
    }

    fn has_values(&self) -> bool {
        self.pkg_url.is_some() || self.pkg_fmt.is_some() || self.bin_dir.is_some()
    }
}

impl BinstallResolutionContext {
    pub fn new(metadata_version: SemverVersion, configured_overrides: BinstallOverrideSet) -> Self {
        Self {
            metadata_version,
            configured_overrides,
        }
    }

    pub fn metadata_version(&self) -> &SemverVersion {
        &self.metadata_version
    }

    fn configured_overrides(&self) -> &BinstallOverrideSet {
        &self.configured_overrides
    }
}

impl TargetOverride {
    fn validate_selector(selector: &str) -> Result<(), BinstallError> {
        if selector.starts_with("cfg(") {
            return TemplateRenderer::validate_cfg(selector);
        }
        let target =
            ArtifactTriple::from_str(selector).map_err(|error| BinstallError::InvalidTarget {
                target: selector.to_owned(),
                reason: error.to_string(),
            })?;
        if target.to_string() != selector {
            return Err(BinstallError::InvalidTarget {
                target: selector.to_owned(),
                reason: "target triple is not canonical".to_owned(),
            });
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for OrderedOverrides {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_map(OverridesVisitor)
    }
}

impl<'de> Visitor<'de> for OverridesVisitor {
    type Value = OrderedOverrides;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a target-to-override table")
    }

    fn visit_map<M>(self, mut map: M) -> Result<Self::Value, M::Error>
    where
        M: MapAccess<'de>,
    {
        let mut overrides = Vec::new();
        while let Some((selector, mut override_fields)) =
            map.next_entry::<String, RawTargetOverride>()?
        {
            TargetOverride::validate_selector(&selector).map_err(M::Error::custom)?;
            override_fields.selector = selector;
            let target_override = TargetOverride {
                selector: override_fields.selector,
                pkg_url: override_fields.pkg_url,
                pkg_fmt: override_fields.pkg_fmt,
                bin_dir: override_fields.bin_dir,
            };
            if overrides
                .iter()
                .any(|existing: &TargetOverride| existing.selector == target_override.selector)
            {
                return Err(M::Error::custom(format!(
                    "duplicate binstall override `{}`",
                    target_override.selector
                )));
            }
            overrides.push(target_override);
        }
        Ok(OrderedOverrides(overrides))
    }
}

impl<'de> Deserialize<'de> for BinstallMetadata {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawBinstallMetadata::deserialize(deserializer)?;
        Ok(Self {
            pkg_url: raw.pkg_url,
            pkg_fmt: raw.pkg_fmt,
            bin_dir: raw.bin_dir,
            overrides: raw.overrides.0,
        })
    }
}

impl BinstallMetadata {
    pub fn candidates_for(
        &self,
        package: &CrateManifest,
        target: &ArtifactTriple,
        binaries: &[String],
        context: &BinstallResolutionContext,
    ) -> Result<Vec<PackageCandidate>, BinstallError> {
        if binaries.is_empty() {
            return Err(BinstallError::EmptyBinaries {
                crate_name: package.name().to_owned(),
            });
        }
        let configured = context.configured_overrides();
        let effective = self.effective_for(target, context)?;
        let source = if configured.has_values() {
            ResolutionSource::CustomOverride
        } else if effective.pkg_url.is_some() {
            ResolutionSource::CrateMetadata
        } else {
            ResolutionSource::GithubRelease
        };
        match effective.pkg_url {
            Some(pkg_url) => {
                let format = PackageFormat::parse(effective.pkg_fmt.as_deref().unwrap_or("tgz"))?;
                PackageCandidate::from_template(
                    CandidateRequest {
                        package,
                        target,
                        binaries,
                    },
                    &pkg_url,
                    format,
                    effective.bin_dir.as_deref(),
                    source,
                )
            }
            None => GithubRelease::candidates_with_overrides(
                package,
                target,
                binaries,
                effective.pkg_fmt.as_deref(),
                effective.bin_dir.as_deref(),
            )
            .map(|candidates| {
                candidates
                    .into_iter()
                    .map(|candidate| candidate.with_source(source))
                    .collect()
            }),
        }
    }

    pub fn pkg_url(&self) -> Option<&str> {
        self.pkg_url.as_deref()
    }

    pub fn pkg_fmt(&self) -> Option<&str> {
        self.pkg_fmt.as_deref()
    }

    pub fn bin_dir(&self) -> Option<&str> {
        self.bin_dir.as_deref()
    }

    fn effective_for(
        &self,
        target: &ArtifactTriple,
        context: &BinstallResolutionContext,
    ) -> Result<EffectiveMetadata, BinstallError> {
        let selected = match self.exact_override(target) {
            Some(selected) => Some(selected),
            None => self.cfg_override(target, context)?,
        };
        let configured = context.configured_overrides();
        let mut effective = EffectiveMetadata {
            pkg_url: self.pkg_url.clone(),
            pkg_fmt: self.pkg_fmt.clone(),
            bin_dir: self.bin_dir.clone(),
        };
        if let Some(selected) = selected {
            if selected.pkg_url.is_some() {
                effective.pkg_url.clone_from(&selected.pkg_url);
            }
            if selected.pkg_fmt.is_some() {
                effective.pkg_fmt.clone_from(&selected.pkg_fmt);
            }
            if selected.bin_dir.is_some() {
                effective.bin_dir.clone_from(&selected.bin_dir);
            }
        }
        if configured.pkg_url.is_some() {
            effective.pkg_url.clone_from(&configured.pkg_url);
        }
        if configured.pkg_fmt.is_some() {
            effective.pkg_fmt.clone_from(&configured.pkg_fmt);
        }
        if configured.bin_dir.is_some() {
            effective.bin_dir.clone_from(&configured.bin_dir);
        }
        Ok(effective)
    }

    fn exact_override(&self, target: &ArtifactTriple) -> Option<&TargetOverride> {
        self.overrides
            .iter()
            .find(|item| item.selector == target.to_string())
    }

    fn cfg_override(
        &self,
        target: &ArtifactTriple,
        context: &BinstallResolutionContext,
    ) -> Result<Option<&TargetOverride>, BinstallError> {
        for item in &self.overrides {
            if item.selector.starts_with("cfg(")
                && TemplateRenderer::cfg_matches(
                    &item.selector,
                    target,
                    context.metadata_version(),
                )?
            {
                return Ok(Some(item));
            }
        }
        Ok(None)
    }
}
