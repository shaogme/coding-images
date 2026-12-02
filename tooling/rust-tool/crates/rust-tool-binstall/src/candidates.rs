use std::collections::BTreeMap;

use rust_tool_model::{ArchiveFormat, ArchivePath, ArtifactTriple, ResolutionSource};
use semver::Version;
use target_lexicon::OperatingSystem;
use url::Url;

use crate::{
    BinstallError,
    manifest::CrateManifest,
    template::{TemplateContext, TemplateRenderer},
};

#[derive(Clone, Copy)]
pub(crate) struct CandidateRequest<'a> {
    pub(crate) package: &'a CrateManifest,
    pub(crate) target: &'a ArtifactTriple,
    pub(crate) binaries: &'a [String],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PackageFormat {
    archive: ArchiveFormat,
    name: &'static str,
    suffix: &'static str,
}

impl PackageFormat {
    fn archive(self) -> ArchiveFormat {
        self.archive
    }

    pub(crate) fn name(self) -> &'static str {
        self.name
    }

    pub(crate) fn suffix(self) -> &'static str {
        self.suffix
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BinaryLocator {
    Exact(ArchivePath),
    Search {
        paths: Vec<ArchivePath>,
        allow_single_directory: bool,
    },
}

impl BinaryLocator {
    fn default_search(
        package: &CrateManifest,
        target: &ArtifactTriple,
        binary: &str,
    ) -> Result<Self, BinstallError> {
        let name = package.name();
        let target_name = target.to_string();
        let version = package.version().to_string();
        let directories = [
            format!("{name}-{target_name}-v{version}"),
            format!("{name}-{target_name}-{version}"),
            format!("{name}-{version}-{target_name}"),
            format!("{name}-v{version}-{target_name}"),
            format!("{name}-{target_name}"),
            format!("{name}-{version}"),
            format!("{name}-v{version}"),
            name.to_owned(),
        ];
        let extension = if target.target().operating_system() == OperatingSystem::Windows {
            ".exe"
        } else {
            ""
        };
        let mut paths = directories
            .iter()
            .map(|directory| ArchivePath::new(format!("{directory}/{binary}{extension}")))
            .collect::<Result<Vec<_>, _>>()?;
        paths.push(ArchivePath::new(format!("{binary}{extension}"))?);
        Ok(Self::Search {
            paths,
            allow_single_directory: true,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageCandidate {
    url: String,
    format: ArchiveFormat,
    source: ResolutionSource,
    binary_locators: BTreeMap<String, BinaryLocator>,
}

impl PackageCandidate {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn format(&self) -> ArchiveFormat {
        self.format
    }

    pub fn source(&self) -> ResolutionSource {
        self.source
    }

    pub fn binary_locators(&self) -> &BTreeMap<String, BinaryLocator> {
        &self.binary_locators
    }

    pub(crate) fn new(
        url: String,
        format: ArchiveFormat,
        source: ResolutionSource,
        binary_locators: BTreeMap<String, BinaryLocator>,
    ) -> Self {
        Self {
            url,
            format,
            source,
            binary_locators,
        }
    }

    pub(crate) fn with_source(mut self, source: ResolutionSource) -> Self {
        self.source = source;
        self
    }

    pub(crate) fn from_template(
        request: CandidateRequest<'_>,
        url_template: &str,
        format: PackageFormat,
        bin_dir_template: Option<&str>,
        source: ResolutionSource,
    ) -> Result<Vec<Self>, BinstallError> {
        if request.binaries.is_empty() {
            return Err(BinstallError::EmptyBinaries {
                crate_name: request.package.name().to_owned(),
            });
        }
        if format.archive() == ArchiveFormat::Raw && bin_dir_template.is_some() {
            return Err(BinstallError::RawPackageHasBinDir);
        }
        let url_uses_binary = TemplateRenderer::uses_variable(url_template, "bin")?;
        let url_uses_subcrate = TemplateRenderer::uses_variable(url_template, "subcrate")?;
        let bin_dir_uses_subcrate = bin_dir_template
            .map(|template| TemplateRenderer::uses_variable(template, "subcrate"))
            .transpose()?
            .unwrap_or(false);
        if (url_uses_subcrate || bin_dir_uses_subcrate)
            && !TemplateContext::repository_has_subcrate(request.package)
        {
            return Ok(Vec::new());
        }
        let architecture_aliases =
            TemplateRenderer::architecture_aliases(request.target, &[url_template])?;
        let mut candidates = Vec::new();
        for architecture_alias in architecture_aliases {
            if url_uses_binary {
                for binary in request.binaries {
                    let context = TemplateContext::new(
                        request.package,
                        request.target,
                        format,
                        Some(binary),
                        architecture_alias.as_deref(),
                    );
                    let url =
                        Self::validated_url(&TemplateRenderer::render(url_template, &context)?)?;
                    let mut locators = BTreeMap::new();
                    locators.insert(
                        binary.clone(),
                        Self::binary_locator(
                            request,
                            binary,
                            format,
                            bin_dir_template,
                            architecture_alias.as_deref(),
                        )?,
                    );
                    candidates.push(Self::new(url, format.archive(), source, locators));
                }
            } else {
                let context = TemplateContext::new(
                    request.package,
                    request.target,
                    format,
                    None,
                    architecture_alias.as_deref(),
                );
                let url = Self::validated_url(&TemplateRenderer::render(url_template, &context)?)?;
                let locators = request
                    .binaries
                    .iter()
                    .map(|binary| {
                        Ok((
                            binary.clone(),
                            Self::binary_locator(
                                request,
                                binary,
                                format,
                                bin_dir_template,
                                architecture_alias.as_deref(),
                            )?,
                        ))
                    })
                    .collect::<Result<_, BinstallError>>()?;
                candidates.push(Self::new(url, format.archive(), source, locators));
            }
        }
        Ok(candidates)
    }

    fn binary_locator(
        request: CandidateRequest<'_>,
        binary: &str,
        format: PackageFormat,
        bin_dir_template: Option<&str>,
        architecture_alias: Option<&str>,
    ) -> Result<BinaryLocator, BinstallError> {
        if let Some(template) = bin_dir_template {
            let uses_binary = TemplateRenderer::uses_variable(template, "bin")?;
            let context = TemplateContext::new(
                request.package,
                request.target,
                format,
                Some(binary),
                architecture_alias,
            );
            let rendered = TemplateRenderer::render(template, &context)?;
            let path = if uses_binary {
                ArchivePath::new(rendered)?
            } else if rendered.is_empty() {
                ArchivePath::new(format!(
                    "{binary}{}",
                    Self::binary_extension(request.target)
                ))?
            } else {
                ArchivePath::new(format!(
                    "{}/{}{}",
                    rendered.trim_end_matches('/'),
                    binary,
                    Self::binary_extension(request.target)
                ))?
            };
            return Ok(BinaryLocator::Exact(path));
        }
        if format.archive() == ArchiveFormat::Raw {
            return Ok(BinaryLocator::Exact(ArchivePath::new(binary.to_owned())?));
        }
        BinaryLocator::default_search(request.package, request.target, binary)
    }

    fn binary_extension(target: &ArtifactTriple) -> &'static str {
        if target.target().operating_system() == OperatingSystem::Windows {
            ".exe"
        } else {
            ""
        }
    }

    fn validated_url(value: &str) -> Result<String, BinstallError> {
        let url = Url::parse(value).map_err(|error| BinstallError::InvalidUrl {
            url: value.to_owned(),
            reason: error.to_string(),
        })?;
        if url.scheme() != "https" || url.host_str().is_none() {
            return Err(BinstallError::InsecureUrl {
                url: value.to_owned(),
            });
        }
        Ok(url.to_string())
    }
}

impl PackageFormat {
    pub(crate) fn parse(value: &str) -> Result<Self, BinstallError> {
        match value {
            "tgz" => Ok(Self {
                archive: ArchiveFormat::TarGz,
                name: "tgz",
                suffix: ".tgz",
            }),
            "tar.gz" => Ok(Self {
                archive: ArchiveFormat::TarGz,
                name: "tar.gz",
                suffix: ".tar.gz",
            }),
            "txz" => Ok(Self {
                archive: ArchiveFormat::Txz,
                name: "txz",
                suffix: ".txz",
            }),
            "tar.xz" => Ok(Self {
                archive: ArchiveFormat::TarXz,
                name: "tar.xz",
                suffix: ".tar.xz",
            }),
            "zip" => Ok(Self {
                archive: ArchiveFormat::Zip,
                name: "zip",
                suffix: ".zip",
            }),
            "bin" | "raw" => Ok(Self {
                archive: ArchiveFormat::Raw,
                name: "bin",
                suffix: "",
            }),
            value => Err(BinstallError::UnsupportedFormat {
                value: value.to_owned(),
            }),
        }
    }

    fn defaults() -> [Self; 6] {
        [
            Self {
                archive: ArchiveFormat::TarGz,
                name: "tar.gz",
                suffix: ".tar.gz",
            },
            Self {
                archive: ArchiveFormat::TarGz,
                name: "tgz",
                suffix: ".tgz",
            },
            Self {
                archive: ArchiveFormat::TarXz,
                name: "tar.xz",
                suffix: ".tar.xz",
            },
            Self {
                archive: ArchiveFormat::Txz,
                name: "txz",
                suffix: ".txz",
            },
            Self {
                archive: ArchiveFormat::Zip,
                name: "zip",
                suffix: ".zip",
            },
            Self {
                archive: ArchiveFormat::Raw,
                name: "bin",
                suffix: "",
            },
        ]
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReleaseRepository {
    url: Url,
    subcrate: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReleasePath {
    base: Url,
    tag: String,
}

pub struct GithubRelease;

impl GithubRelease {
    pub fn candidates_for(
        package: &CrateManifest,
        target: &ArtifactTriple,
        binaries: &[String],
    ) -> Result<Vec<PackageCandidate>, BinstallError> {
        Self::candidates_with_overrides(package, target, binaries, None, None)
    }

    pub(crate) fn candidates_with_overrides(
        package: &CrateManifest,
        target: &ArtifactTriple,
        binaries: &[String],
        package_format: Option<&str>,
        bin_dir: Option<&str>,
    ) -> Result<Vec<PackageCandidate>, BinstallError> {
        if binaries.is_empty() {
            return Err(BinstallError::EmptyBinaries {
                crate_name: package.name().to_owned(),
            });
        }
        let formats = match package_format {
            Some(value) => vec![PackageFormat::parse(value)?],
            None => PackageFormat::defaults().into_iter().collect(),
        };
        let repository = package
            .repository()
            .ok_or_else(|| BinstallError::MissingRepository {
                crate_name: package.name().to_owned(),
            })?;
        let release = ReleaseRepository::parse(repository)?;
        let request = CandidateRequest {
            package,
            target,
            binaries,
        };
        let mut candidates = Vec::new();
        let mut asset_names = vec![package.name()];
        if binaries.len() == 1 && binaries[0] != package.name() {
            asset_names.push(&binaries[0]);
        }
        for asset_name in asset_names {
            for format in &formats {
                for path in release.paths(asset_name, package.version()) {
                    for filename in Self::filenames(asset_name, target, package.version(), *format)
                    {
                        let url = path.join(&filename)?;
                        candidates.extend(PackageCandidate::from_template(
                            CandidateRequest {
                                package: request.package,
                                target: request.target,
                                binaries: request.binaries,
                            },
                            &url,
                            *format,
                            bin_dir,
                            ResolutionSource::GithubRelease,
                        )?);
                    }
                }
            }
        }
        Ok(candidates)
    }

    pub(crate) fn template_repository(repository: &str) -> (String, Option<String>) {
        match ReleaseRepository::parse(repository) {
            Ok(release) => (release.url.to_string(), release.subcrate),
            Err(_) => (repository.to_owned(), None),
        }
    }

    fn filenames(
        name: &str,
        target: &ArtifactTriple,
        version: &Version,
        format: PackageFormat,
    ) -> Vec<String> {
        let target = target.to_string();
        let version = version.to_string();
        [
            format!("{name}-{target}-v{version}"),
            format!("{name}-{target}-{version}"),
            format!("{name}-{version}-{target}"),
            format!("{name}-v{version}-{target}"),
            format!("{name}_{target}_v{version}"),
            format!("{name}_{target}_{version}"),
            format!("{name}_{version}_{target}"),
            format!("{name}_v{version}_{target}"),
            format!("{name}-{target}"),
            format!("{name}_{target}"),
        ]
        .into_iter()
        .map(|stem| format!("{stem}{}", format.suffix))
        .collect()
    }
}

pub struct QuickInstall;

impl QuickInstall {
    pub fn candidates_for(
        package: &CrateManifest,
        target: &ArtifactTriple,
        binaries: &[String],
    ) -> Result<Vec<PackageCandidate>, BinstallError> {
        if binaries.is_empty() {
            return Err(BinstallError::EmptyBinaries {
                crate_name: package.name().to_owned(),
            });
        }
        let format = PackageFormat::parse("tgz")?;
        let mut candidates = Vec::new();
        for (tag, filename) in Self::release_names(package, target) {
            let url = Self::release_url(&tag, &filename)?;
            candidates.extend(PackageCandidate::from_template(
                CandidateRequest {
                    package,
                    target,
                    binaries,
                },
                &url,
                format,
                Some("{bin}"),
                ResolutionSource::QuickInstall,
            )?);
        }
        Ok(candidates)
    }

    fn release_names(package: &CrateManifest, target: &ArtifactTriple) -> [(String, String); 2] {
        let name = package.name();
        let version = package.version();
        let target = target.to_string();
        let asset = format!("{name}-{version}-{target}.tar.gz");
        [
            (format!("{name}-{version}"), asset.clone()),
            (format!("{name}-{version}-{target}"), asset),
        ]
    }

    fn release_url(tag: &str, filename: &str) -> Result<String, BinstallError> {
        let mut url =
            Url::parse("https://github.com/cargo-bins/cargo-quickinstall").map_err(|error| {
                BinstallError::InvalidUrl {
                    url: "https://github.com/cargo-bins/cargo-quickinstall".to_owned(),
                    reason: error.to_string(),
                }
            })?;
        let invalid_url = url.to_string();
        url.path_segments_mut()
            .map_err(|_| BinstallError::InvalidUrl {
                url: invalid_url,
                reason: "cannot append release path segments".to_owned(),
            })?
            .extend(["releases", "download", tag, filename]);
        Ok(url.to_string())
    }
}

impl ReleaseRepository {
    fn parse(repository: &str) -> Result<Self, BinstallError> {
        let url = Url::parse(repository).map_err(|error| BinstallError::UnsupportedRepository {
            repository: format!("{repository} ({error})"),
        })?;
        let path = url
            .path_segments()
            .map(|segments| segments.map(str::to_owned).collect::<Vec<_>>())
            .unwrap_or_default();
        if url.scheme() != "https"
            || url.host_str() != Some("github.com")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || path.len() < 2
        {
            return Err(BinstallError::UnsupportedRepository {
                repository: repository.to_owned(),
            });
        }
        let mut base = url;
        let repo_path = format!("/{}/{}", path[0], path[1].trim_end_matches(".git"));
        base.set_path(&repo_path);
        base.set_query(None);
        base.set_fragment(None);
        let subcrate = match path.get(2).map(String::as_str) {
            Some("tree" | "blob") => path
                .get(4..)
                .map(|parts| parts.join("/"))
                .filter(|value| !value.is_empty()),
            _ => None,
        };
        Ok(Self {
            url: base,
            subcrate,
        })
    }

    fn paths(&self, name: &str, version: &Version) -> Vec<ReleasePath> {
        let version = version.to_string();
        let mut tags = vec![version.clone(), format!("v{version}")];
        if let Some(subcrate) = &self.subcrate {
            tags.extend([
                format!("{subcrate}%2F{version}"),
                format!("{subcrate}%2Fv{version}"),
            ]);
        }
        tags.extend([format!("{name}-v{version}"), format!("{name}-{version}")]);
        tags.into_iter()
            .map(|tag| ReleasePath {
                base: self.url.clone(),
                tag,
            })
            .collect()
    }
}

impl ReleasePath {
    fn join(&self, filename: &str) -> Result<String, BinstallError> {
        let raw_url = format!(
            "{}/releases/download/{}/{}",
            self.base.as_str().trim_end_matches('/'),
            self.tag,
            filename
        );
        let url = Url::parse(&raw_url).map_err(|error| BinstallError::InvalidUrl {
            url: raw_url,
            reason: error.to_string(),
        })?;
        Ok(url.to_string())
    }
}
