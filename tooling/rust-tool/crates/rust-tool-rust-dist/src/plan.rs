use std::collections::BTreeSet;

use rust_tool_model::{HostTriple, Sha256Digest, TargetTriple, ToolchainComponent};
use url::Url;

use crate::{
    ComponentArtifact, RustDistArchiveFormat, RustDistError, RustDistManifest, RustDistPlan,
    TargetComponentGroup,
    component::ComponentSelector,
    manifest::{ManifestComponentReference, ManifestPackage, ManifestPackageTarget},
};

pub(crate) struct SelectedArchive {
    pub(crate) url: String,
    pub(crate) digest: String,
    pub(crate) format: RustDistArchiveFormat,
}

pub(crate) struct RustDistPlanner;

impl RustDistPlanner {
    pub(crate) fn resolve(
        manifest: &RustDistManifest,
        host: &HostTriple,
        extensions: &[ToolchainComponent],
        rust_targets: &[TargetTriple],
    ) -> Result<RustDistPlan, RustDistError> {
        let host_name = host.to_string();
        let rust_package = Self::package(manifest, "rust")?;
        let rust_record = Self::package_target(rust_package, "rust", &host_name)?;
        Self::ensure_available(rust_record, "rust", &host_name)?;

        let host_components =
            Self::resolve_host_components(manifest, rust_record, host, extensions)?;
        let target_components = Self::resolve_targets(manifest, rust_targets)?;
        Ok(RustDistPlan::new(
            manifest.date(),
            manifest.compiler_version(),
            host.clone(),
            host_components,
            target_components,
        ))
    }

    fn resolve_host_components(
        manifest: &RustDistManifest,
        rust_record: &ManifestPackageTarget,
        host: &HostTriple,
        extensions: &[ToolchainComponent],
    ) -> Result<Vec<ComponentArtifact>, RustDistError> {
        let mut requested = vec![
            ToolchainComponent::Rustc,
            ToolchainComponent::Cargo,
            ToolchainComponent::RustStd,
        ];
        requested.extend_from_slice(extensions);
        let mut resolved_names = BTreeSet::new();
        let mut artifacts = Vec::new();
        for component in requested {
            let package_name = ComponentSelector::package_name(component);
            if !resolved_names.insert(package_name) {
                continue;
            }
            let reference = Self::declared_reference(rust_record, package_name, host)?;
            let package_target = Self::package_target(
                Self::package(manifest, package_name)?,
                package_name,
                &reference.target,
            )?;
            Self::ensure_available(package_target, package_name, &reference.target)?;
            artifacts.push(Self::artifact(
                package_name,
                &reference.target,
                package_target,
            )?);
        }
        Ok(artifacts)
    }

    fn resolve_targets(
        manifest: &RustDistManifest,
        rust_targets: &[TargetTriple],
    ) -> Result<Vec<TargetComponentGroup>, RustDistError> {
        let mut groups = Vec::with_capacity(rust_targets.len());
        let mut seen_targets = BTreeSet::new();
        for target in rust_targets {
            let target_name = target.to_string();
            if !seen_targets.insert(target_name.clone()) {
                continue;
            }
            let package_target = Self::package_target(
                Self::package(manifest, "rust-std")?,
                "rust-std",
                &target_name,
            )?;
            Self::ensure_available(package_target, "rust-std", &target_name)?;
            let artifact = Self::artifact("rust-std", &target_name, package_target)?;
            groups.push(TargetComponentGroup::new(target.clone(), vec![artifact]));
        }
        Ok(groups)
    }

    fn declared_reference<'a>(
        rust_record: &'a ManifestPackageTarget,
        package_name: &str,
        host: &HostTriple,
    ) -> Result<&'a ManifestComponentReference, RustDistError> {
        let host_name = host.to_string();
        let references = rust_record
            .components
            .iter()
            .chain(rust_record.extensions.iter());
        let mut exact = None;
        let mut exact_is_ambiguous = false;
        let mut wildcard = None;
        let mut wildcard_is_ambiguous = false;
        let mut mismatched = None;
        for reference in references {
            if reference.pkg != package_name {
                continue;
            }
            match reference.target.as_str() {
                target if target == host_name => {
                    if exact.replace(reference).is_some() {
                        exact_is_ambiguous = true;
                    }
                }
                "*" => {
                    if wildcard.replace(reference).is_some() {
                        wildcard_is_ambiguous = true;
                    }
                }
                _ => {
                    mismatched.get_or_insert(reference);
                }
            }
        }
        if exact_is_ambiguous {
            return Err(RustDistError::AmbiguousComponentReference {
                package: package_name.to_owned(),
                host: host_name,
            });
        }
        if let Some(reference) = exact {
            return Ok(reference);
        }
        if wildcard_is_ambiguous {
            return Err(RustDistError::AmbiguousComponentReference {
                package: package_name.to_owned(),
                host: host_name,
            });
        }
        if let Some(reference) = wildcard {
            return Ok(reference);
        }
        if let Some(reference) = mismatched {
            return Err(RustDistError::ComponentTargetMismatch {
                package: package_name.to_owned(),
                host: host_name,
                declared_target: reference.target.clone(),
            });
        }
        Err(RustDistError::ComponentNotDeclared {
            package: package_name.to_owned(),
            host: host_name,
        })
    }

    fn package<'a>(
        manifest: &'a RustDistManifest,
        package_name: &str,
    ) -> Result<&'a ManifestPackage, RustDistError> {
        manifest
            .packages()
            .get(package_name)
            .ok_or_else(|| RustDistError::MissingPackage {
                package: package_name.to_owned(),
            })
    }

    fn package_target<'a>(
        package: &'a ManifestPackage,
        package_name: &str,
        target: &str,
    ) -> Result<&'a ManifestPackageTarget, RustDistError> {
        package
            .target
            .get(target)
            .ok_or_else(|| RustDistError::MissingTarget {
                package: package_name.to_owned(),
                target: target.to_owned(),
            })
    }

    fn ensure_available(
        record: &ManifestPackageTarget,
        package: &str,
        target: &str,
    ) -> Result<(), RustDistError> {
        if record.available == Some(true) {
            return Ok(());
        }
        Err(RustDistError::Unavailable {
            package: package.to_owned(),
            target: target.to_owned(),
        })
    }

    fn artifact(
        package: &str,
        target: &str,
        record: &ManifestPackageTarget,
    ) -> Result<ComponentArtifact, RustDistError> {
        let selected = Self::selected_archive(package, target, record)?;
        Self::validate_https_url(package, target, &selected.url)?;
        let sha256 = Sha256Digest::new(selected.digest.clone()).map_err(|_| {
            RustDistError::InvalidChecksum {
                package: package.to_owned(),
                target: target.to_owned(),
                digest: selected.digest,
            }
        })?;
        Ok(ComponentArtifact::new(
            package,
            target,
            selected.url,
            selected.format,
            sha256,
        ))
    }

    pub(crate) fn selected_archive(
        package: &str,
        target: &str,
        record: &ManifestPackageTarget,
    ) -> Result<SelectedArchive, RustDistError> {
        if let Some(url) = &record.zst_url {
            let digest = record
                .zst_hash
                .as_ref()
                .ok_or_else(|| Self::missing_checksum(package, target, "tar.zst"))?;
            let format = Self::archive_format(package, target, url)?;
            if format != RustDistArchiveFormat::TarZst {
                return Err(RustDistError::UnsupportedArchiveFormat {
                    package: package.to_owned(),
                    target: target.to_owned(),
                    url: url.to_owned(),
                });
            }
            return Ok(SelectedArchive {
                url: url.clone(),
                digest: digest.clone(),
                format,
            });
        }
        if let Some(url) = &record.xz_url {
            let digest = record
                .xz_hash
                .as_ref()
                .ok_or_else(|| Self::missing_checksum(package, target, "tar.xz"))?;
            let format = Self::archive_format(package, target, url)?;
            if format != RustDistArchiveFormat::TarXz {
                return Err(RustDistError::UnsupportedArchiveFormat {
                    package: package.to_owned(),
                    target: target.to_owned(),
                    url: url.to_owned(),
                });
            }
            return Ok(SelectedArchive {
                url: url.clone(),
                digest: digest.clone(),
                format,
            });
        }

        let url = record
            .url
            .as_ref()
            .ok_or_else(|| RustDistError::MissingUrl {
                package: package.to_owned(),
                target: target.to_owned(),
            })?;
        let format = Self::archive_format(package, target, url)?;
        let format_name = Self::archive_format_name(format);
        let digest = record
            .hash
            .as_ref()
            .ok_or_else(|| Self::missing_checksum(package, target, format_name))?;
        Ok(SelectedArchive {
            url: url.clone(),
            digest: digest.clone(),
            format,
        })
    }

    fn archive_format_name(format: RustDistArchiveFormat) -> &'static str {
        match format {
            RustDistArchiveFormat::TarZst => "tar.zst",
            RustDistArchiveFormat::TarXz => "tar.xz",
            RustDistArchiveFormat::TarGz => "tar.gz",
        }
    }

    fn archive_format(
        package: &str,
        target: &str,
        url: &str,
    ) -> Result<RustDistArchiveFormat, RustDistError> {
        let parsed = Url::parse(url).map_err(|_| RustDistError::InvalidUrl {
            package: package.to_owned(),
            target: target.to_owned(),
            url: url.to_owned(),
        })?;
        let path = parsed.path();
        let format = if path.ends_with(".tar.zst") {
            Some(RustDistArchiveFormat::TarZst)
        } else if path.ends_with(".tar.xz") {
            Some(RustDistArchiveFormat::TarXz)
        } else if path.ends_with(".tar.gz") {
            Some(RustDistArchiveFormat::TarGz)
        } else {
            None
        };
        format.ok_or_else(|| RustDistError::UnsupportedArchiveFormat {
            package: package.to_owned(),
            target: target.to_owned(),
            url: url.to_owned(),
        })
    }

    fn validate_https_url(package: &str, target: &str, url: &str) -> Result<(), RustDistError> {
        let parsed = Url::parse(url).map_err(|_| RustDistError::InvalidUrl {
            package: package.to_owned(),
            target: target.to_owned(),
            url: url.to_owned(),
        })?;
        if parsed.scheme() != "https"
            || parsed.host_str() != Some("static.rust-lang.org")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !url.starts_with("https://static.rust-lang.org/dist/")
            || url.bytes().any(|byte| matches!(byte, b'%' | b'\\' | b'@'))
            || parsed
                .path()
                .strip_prefix("/dist/")
                .unwrap_or_default()
                .split('/')
                .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        {
            return Err(RustDistError::InsecureUrl {
                url: url.to_owned(),
            });
        }
        Ok(())
    }

    fn missing_checksum(package: &str, target: &str, format: &str) -> RustDistError {
        RustDistError::MissingChecksum {
            package: package.to_owned(),
            target: target.to_owned(),
            format: format.to_owned(),
        }
    }
}
