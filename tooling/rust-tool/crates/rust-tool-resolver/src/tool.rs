use std::collections::BTreeMap;

use hex::encode;
use rust_tool_binstall::{
    BinaryLocator, BinstallError, BinstallOverrideSet, BinstallResolutionContext, CrateManifest,
    GithubRelease, PackageCandidate, QuickInstall,
};
use rust_tool_config::{ResolutionStrategy, ToolConfig, ToolKind, VersionPolicy};
use rust_tool_lock::{ToolArtifactLock, ToolLock};
use rust_tool_model::{
    ArchiveFormat, ArchivePath, ArtifactTriple, CommandId, ResolutionSource, SemverVersion,
    Sha256Digest, ToolId,
};
use rust_tool_net::NetError;
use semver::Version;
use sha2::{Digest, Sha256};
use tracing::debug;

use crate::{
    error::ResolverError,
    sources::{
        CrateVersionRecord, DownloadedArtifact, GithubReleaseRecord, GithubTagRecord, HttpSource,
    },
};

pub(crate) struct ToolResolver {
    source: HttpSource,
}

struct SelectedVersion {
    version: SemverVersion,
    repository_tag: Option<String>,
    release: Option<GithubReleaseRecord>,
    crate_checksum: Option<Sha256Digest>,
}

struct ResolvedArtifact {
    target: ArtifactTriple,
    artifact: ToolArtifactLock,
}

struct CargoArtifactRequest<'a> {
    tool_id: &'a ToolId,
    tool: &'a ToolConfig,
    manifest: &'a CrateManifest,
    target: &'a ArtifactTriple,
    binstall_metadata_version: &'a SemverVersion,
}

impl ToolResolver {
    pub(crate) fn new(source: HttpSource) -> Self {
        Self { source }
    }

    pub(crate) async fn resolve(
        &self,
        tool_id: &ToolId,
        tool: &ToolConfig,
        targets: &[ArtifactTriple],
        binstall_metadata_version: &SemverVersion,
    ) -> Result<ToolLock, ResolverError> {
        let selected = self.select_version(tool_id, tool).await?;
        let mut crate_manifest = None;
        if tool.kind() == ToolKind::CargoPrebuilt {
            let crate_name = tool
                .crate_name()
                .expect("validated cargo-prebuilt config has a crate name");
            let checksum = selected
                .crate_checksum
                .as_ref()
                .expect("cargo version selection includes its registry checksum");
            let archive = self
                .source
                .crate_archive(crate_name, &selected.version.to_string())
                .await?;
            let actual = digest_bytes(&archive)?;
            if &actual != checksum {
                return Err(ResolverError::CrateChecksumMismatch {
                    crate_name: crate_name.to_owned(),
                    version: selected.version.to_string(),
                    expected: checksum.to_string(),
                    actual: actual.to_string(),
                });
            }
            let manifest = CrateManifest::from_crate_archive(&archive)?;
            if manifest.name() != crate_name
                || manifest.version().to_string() != selected.version.to_string()
            {
                return Err(ResolverError::CrateManifestMismatch {
                    crate_name: crate_name.to_owned(),
                    expected_version: selected.version.to_string(),
                    actual_name: manifest.name().to_owned(),
                    actual_version: manifest.version().to_string(),
                });
            }
            crate_manifest = Some(manifest);
        }

        let mut artifacts = BTreeMap::new();
        for target in targets {
            let artifact = match tool.kind() {
                ToolKind::CargoPrebuilt => {
                    self.resolve_cargo_artifact(CargoArtifactRequest {
                        tool_id,
                        tool,
                        manifest: crate_manifest
                            .as_ref()
                            .expect("cargo manifest was loaded before artifact resolution"),
                        target,
                        binstall_metadata_version,
                    })
                    .await?
                }
                ToolKind::GithubRelease => {
                    self.resolve_github_artifact(tool_id, tool, &selected, target)
                        .await?
                }
                ToolKind::RustupDist => {
                    self.resolve_rustup_artifact(tool_id, &selected.version, target)
                        .await?
                }
            };
            artifacts.insert(artifact.target.to_string(), artifact.artifact);
        }

        Ok(ToolLock {
            version: selected.version,
            provider: tool.kind(),
            crate_name: tool.crate_name().map(str::to_owned),
            crate_checksum: selected.crate_checksum,
            repository: tool.repository().map(str::to_owned),
            release_tag: selected.repository_tag,
            artifacts,
        })
    }

    async fn select_version(
        &self,
        tool_id: &ToolId,
        tool: &ToolConfig,
    ) -> Result<SelectedVersion, ResolverError> {
        match tool.kind() {
            ToolKind::CargoPrebuilt => {
                let crate_name = tool
                    .crate_name()
                    .expect("validated cargo-prebuilt config has a crate name");
                let versions = self.source.crate_versions(crate_name).await?;
                let (version, checksum) =
                    select_crate_record(crate_name, tool.version(), &versions)?;
                Ok(SelectedVersion {
                    version,
                    repository_tag: None,
                    release: None,
                    crate_checksum: Some(checksum),
                })
            }
            ToolKind::GithubRelease => {
                let repository = tool
                    .repository()
                    .expect("validated release config has a repository");
                let releases = self.source.github_releases(repository).await?;
                let release = select_release(tool_id.as_str(), tool.version(), &releases)?;
                let version = release_version(tool_id.as_str(), &release.tag_name)?;
                Ok(SelectedVersion {
                    version,
                    repository_tag: Some(release.tag_name.clone()),
                    release: Some(release),
                    crate_checksum: None,
                })
            }
            ToolKind::RustupDist => {
                let repository = tool
                    .repository()
                    .expect("validated Rustup config has a repository");
                let tags = self.source.github_tags(repository).await?;
                let version = select_rustup_version(tool_id.as_str(), tool.version(), &tags)?;
                Ok(SelectedVersion {
                    version,
                    repository_tag: None,
                    release: None,
                    crate_checksum: None,
                })
            }
        }
    }

    async fn resolve_cargo_artifact(
        &self,
        request: CargoArtifactRequest<'_>,
    ) -> Result<ResolvedArtifact, ResolverError> {
        let CargoArtifactRequest {
            tool_id,
            tool,
            manifest,
            target,
            binstall_metadata_version,
        } = request;
        let binaries = tool
            .commands()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let overrides = tool.binstall().map(|value| {
            BinstallOverrideSet::new(
                value.pkg_url().map(str::to_owned),
                value.pkg_fmt().map(str::to_owned),
                value.bin_dir().map(str::to_owned),
            )
        });
        let context = BinstallResolutionContext::new(
            binstall_metadata_version.clone(),
            overrides.unwrap_or_default(),
        );
        let strategies = tool
            .strategies()
            .expect("validated cargo-prebuilt config has resolution strategies");
        let mut saw_per_binary_candidate = false;
        let mut tried_sources = Vec::new();
        for strategy in strategies.iter().copied() {
            let strategy_name = resolution_strategy_name(strategy);
            let result = match strategy {
                ResolutionStrategy::CrateMetadata => manifest
                    .binstall()
                    .candidates_for(manifest, target, &binaries, &context),
                ResolutionStrategy::QuickInstall => {
                    QuickInstall::candidates_for(manifest, target, &binaries)
                }
            };
            let candidates = match result {
                Ok(candidates) => candidates,
                Err(BinstallError::MissingRepository { .. }) => Vec::new(),
                Err(BinstallError::MissingTemplateValue { name, .. })
                    if matches!(name.as_str(), "repo" | "subcrate") =>
                {
                    Vec::new()
                }
                Err(error) => return Err(error.into()),
            };
            if candidates.is_empty() {
                tried_sources.push(format!("{strategy_name}: no candidate URL was produced"));
            }
            for candidate in candidates {
                if !tool
                    .commands()
                    .iter()
                    .all(|command| candidate.binary_locators().contains_key(command.as_str()))
                {
                    saw_per_binary_candidate |= tool.commands().len() > 1;
                    tried_sources.push(format!(
                        "{strategy_name} {}: candidate cannot provide every configured command",
                        candidate.url()
                    ));
                    continue;
                }
                match self.resolve_candidate(&candidate, tool.commands()).await {
                    Ok(downloaded) => {
                        let binaries = match downloaded.binaries {
                            Some(binaries) => binaries,
                            None => resolve_binary_paths(tool, &candidate)?,
                        };
                        return Ok(ResolvedArtifact {
                            target: target.clone(),
                            artifact: ToolArtifactLock {
                                version: SemverVersion::new(manifest.version().clone()),
                                url: candidate.url().to_owned(),
                                sha256: downloaded.checksum,
                                format: candidate.format(),
                                resolution: match (strategy, candidate.source()) {
                                    (
                                        ResolutionStrategy::CrateMetadata,
                                        ResolutionSource::GithubRelease,
                                    ) => ResolutionSource::CrateMetadata,
                                    (_, source) => source,
                                },
                                binaries,
                            },
                        });
                    }
                    Err(error) if is_unusable_candidate(&error) => {
                        tried_sources.push(format!("{strategy_name} {}: {error}", candidate.url()));
                        debug!(tool = %tool_id, %target, url = candidate.url(), %error, "candidate artifact is unusable");
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        if saw_per_binary_candidate {
            return Err(ResolverError::PerBinaryArtifactUnsupported {
                tool: tool_id.to_string(),
                target: target.to_string(),
            });
        }
        Err(ResolverError::NoPrebuiltArtifact {
            tool: tool_id.to_string(),
            package: manifest.name().to_owned(),
            version: manifest.version().to_string(),
            target: target.to_string(),
            tried_sources,
        })
    }

    async fn resolve_github_artifact(
        &self,
        tool_id: &ToolId,
        tool: &ToolConfig,
        selected: &SelectedVersion,
        target: &ArtifactTriple,
    ) -> Result<ResolvedArtifact, ResolverError> {
        let release = selected
            .release
            .as_ref()
            .expect("GitHub release metadata was selected");
        let manifest = synthetic_manifest(tool_id, tool, &selected.version)?;
        let binaries = tool
            .commands()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let candidates = GithubRelease::candidates_for(&manifest, target, &binaries)?;
        let mut tried_sources = Vec::new();
        if candidates.is_empty() {
            tried_sources.push("GitHub release: no candidate URL was produced".to_owned());
        }
        for candidate in candidates {
            let Some(asset) = release
                .assets
                .iter()
                .find(|asset| asset.browser_download_url == candidate.url())
            else {
                tried_sources.push(format!(
                    "GitHub release {}: asset is absent from release metadata",
                    candidate.url()
                ));
                continue;
            };
            let downloaded = match self.resolve_candidate(&candidate, tool.commands()).await {
                Ok(downloaded) => downloaded,
                Err(error) if is_unusable_candidate(&error) => {
                    tried_sources.push(format!("GitHub release {}: {error}", candidate.url()));
                    continue;
                }
                Err(error) => return Err(error),
            };
            verify_optional_github_digest(
                tool_id.as_str(),
                asset.digest.as_deref(),
                &downloaded.checksum,
            )?;
            let binaries = match downloaded.binaries {
                Some(binaries) => binaries,
                None => resolve_binary_paths(tool, &candidate)?,
            };
            return Ok(ResolvedArtifact {
                target: target.clone(),
                artifact: ToolArtifactLock {
                    version: selected.version.clone(),
                    url: candidate.url().to_owned(),
                    sha256: downloaded.checksum,
                    format: candidate.format(),
                    resolution: ResolutionSource::GithubRelease,
                    binaries,
                },
            });
        }
        Err(ResolverError::NoPrebuiltArtifact {
            tool: tool_id.to_string(),
            package: tool_id.to_string(),
            version: selected.version.to_string(),
            target: target.to_string(),
            tried_sources,
        })
    }

    async fn resolve_rustup_artifact(
        &self,
        tool_id: &ToolId,
        version: &SemverVersion,
        target: &ArtifactTriple,
    ) -> Result<ResolvedArtifact, ResolverError> {
        let target_name = target.to_string();
        let version_name = version.to_string();
        let url = format!(
            "https://static.rust-lang.org/rustup/archive/{version_name}/{target_name}/rustup-init"
        );
        let checksum = self
            .source
            .rustup_checksum(&version_name, &target_name)
            .await?;
        let expected = parse_sidecar_digest(&checksum, tool_id.as_str())?;
        let actual = self.source.download_raw_digest(&url).await?;
        if actual != expected {
            return Err(ResolverError::ArtifactChecksumMismatch {
                url,
                expected: expected.to_string(),
                actual: actual.to_string(),
            });
        }
        let command = tool_id
            .as_str()
            .parse::<CommandId>()
            .expect("rustup tool ID is also its command ID");
        let binary = ArchivePath::new("rustup-init".to_owned())?;
        Ok(ResolvedArtifact {
            target: target.clone(),
            artifact: ToolArtifactLock {
                version: version.clone(),
                url,
                sha256: actual,
                format: ArchiveFormat::Raw,
                resolution: ResolutionSource::RustupDist,
                binaries: BTreeMap::from([(command, binary)]),
            },
        })
    }

    async fn resolve_candidate(
        &self,
        candidate: &PackageCandidate,
        commands: &[CommandId],
    ) -> Result<DownloadedArtifact, ResolverError> {
        self.source.download_candidate(candidate, commands).await
    }
}

fn is_unusable_candidate(error: &ResolverError) -> bool {
    matches!(
        error,
        ResolverError::Http(NetError::HttpStatus { status: 404, .. })
            | ResolverError::ArchiveInspection { .. }
            | ResolverError::MissingBinary { .. }
            | ResolverError::EmptyArtifact { .. }
    )
}

fn resolution_strategy_name(strategy: ResolutionStrategy) -> &'static str {
    match strategy {
        ResolutionStrategy::CrateMetadata => "crate-metadata",
        ResolutionStrategy::QuickInstall => "quick-install",
    }
}

fn select_crate_record(
    crate_name: &str,
    policy: &VersionPolicy,
    versions: &[CrateVersionRecord],
) -> Result<(SemverVersion, Sha256Digest), ResolverError> {
    let selected = match policy {
        VersionPolicy::LatestStable => versions
            .iter()
            .filter(|record| !record.yanked)
            .filter_map(|record| {
                parse_stable_version(crate_name, &record.num)
                    .ok()
                    .map(|version| (version, record))
            })
            .max_by(|left, right| left.0.cmp(&right.0)),
        VersionPolicy::Exact(exact) => versions
            .iter()
            .find(|record| record.num == exact.to_string() && !record.yanked)
            .and_then(|record| {
                Version::parse(&record.num)
                    .ok()
                    .map(|version| (SemverVersion::new(version), record))
            }),
    };
    let (version, record) = selected.ok_or_else(|| match policy {
        VersionPolicy::Exact(version) => ResolverError::VersionUnavailable {
            package: crate_name.to_owned(),
            version: version.to_string(),
        },
        VersionPolicy::LatestStable => ResolverError::NoStableVersion {
            provider: "crates.io".to_owned(),
            package: crate_name.to_owned(),
        },
    })?;
    let checksum =
        Sha256Digest::new(record.checksum.clone()).map_err(|_| ResolverError::InvalidDigest {
            package: crate_name.to_owned(),
            digest: record.checksum.clone(),
        })?;
    Ok((version, checksum))
}

fn select_release(
    package: &str,
    policy: &VersionPolicy,
    releases: &[GithubReleaseRecord],
) -> Result<GithubReleaseRecord, ResolverError> {
    let mut matching = releases
        .iter()
        .filter(|release| !release.prerelease && !release.draft);
    match policy {
        VersionPolicy::LatestStable => matching
            .filter_map(|release| {
                let version = release_version(package, &release.tag_name).ok()?;
                version
                    .version()
                    .pre
                    .is_empty()
                    .then_some((version, release))
            })
            .max_by(|left, right| left.0.cmp(&right.0))
            .map(|(_, release)| release.clone())
            .ok_or_else(|| ResolverError::NoStableVersion {
                provider: "GitHub".to_owned(),
                package: package.to_owned(),
            }),
        VersionPolicy::Exact(version) => matching
            .find(|release| {
                release_version(package, &release.tag_name)
                    .is_ok_and(|release_version| release_version == *version)
            })
            .cloned()
            .ok_or_else(|| ResolverError::VersionUnavailable {
                package: package.to_owned(),
                version: version.to_string(),
            }),
    }
}

fn select_rustup_version(
    package: &str,
    policy: &VersionPolicy,
    tags: &[GithubTagRecord],
) -> Result<SemverVersion, ResolverError> {
    let mut stable_tags = tags.iter().filter_map(|tag| {
        let version = release_version(package, &tag.name).ok()?;
        version.version().pre.is_empty().then_some(version)
    });
    match policy {
        VersionPolicy::LatestStable => {
            stable_tags
                .max()
                .ok_or_else(|| ResolverError::NoStableVersion {
                    provider: "GitHub tags".to_owned(),
                    package: package.to_owned(),
                })
        }
        VersionPolicy::Exact(exact) => {
            stable_tags.find(|version| version == exact).ok_or_else(|| {
                ResolverError::VersionUnavailable {
                    package: package.to_owned(),
                    version: exact.to_string(),
                }
            })
        }
    }
}

fn release_version(package: &str, tag: &str) -> Result<SemverVersion, ResolverError> {
    let value = tag.strip_prefix('v').unwrap_or(tag);
    let version = Version::parse(value).map_err(|error| ResolverError::InvalidVersion {
        package: package.to_owned(),
        version: tag.to_owned(),
        reason: error.to_string(),
    })?;
    Ok(SemverVersion::new(version))
}

fn parse_stable_version(package: &str, value: &str) -> Result<SemverVersion, ResolverError> {
    let version = Version::parse(value).map_err(|error| ResolverError::InvalidVersion {
        package: package.to_owned(),
        version: value.to_owned(),
        reason: error.to_string(),
    })?;
    if !version.pre.is_empty() {
        return Err(ResolverError::InvalidVersion {
            package: package.to_owned(),
            version: value.to_owned(),
            reason: "a stable version cannot contain a prerelease suffix".to_owned(),
        });
    }
    Ok(SemverVersion::new(version))
}

fn digest_bytes(bytes: &[u8]) -> Result<Sha256Digest, ResolverError> {
    let mut digest = Sha256::new();
    digest.update(bytes);
    let value = encode(digest.finalize());
    Sha256Digest::new(value).map_err(|_| ResolverError::InvalidDigest {
        package: "downloaded crate".to_owned(),
        digest: "computed digest failed validation".to_owned(),
    })
}

fn resolve_binary_paths(
    tool: &ToolConfig,
    candidate: &PackageCandidate,
) -> Result<BTreeMap<CommandId, ArchivePath>, ResolverError> {
    let mut binaries = BTreeMap::new();
    for command in tool.commands() {
        let locator = candidate
            .binary_locators()
            .get(command.as_str())
            .ok_or_else(|| ResolverError::MissingBinary {
                url: candidate.url().to_owned(),
                command: command.to_string(),
            })?;
        let path = match locator {
            BinaryLocator::Exact(path) => path.clone(),
            BinaryLocator::Search { .. } => {
                return Err(ResolverError::MissingBinary {
                    url: candidate.url().to_owned(),
                    command: command.to_string(),
                });
            }
        };
        binaries.insert(command.clone(), path);
    }
    Ok(binaries)
}

fn synthetic_manifest(
    tool_id: &ToolId,
    tool: &ToolConfig,
    version: &SemverVersion,
) -> Result<CrateManifest, ResolverError> {
    let repository = tool
        .repository()
        .expect("validated GitHub release config has a repository");
    let mut source = format!(
        "[package]\nname = \"{}\"\nversion = \"{}\"\nrepository = \"https://github.com/{}\"\n",
        tool_id.as_str(),
        version,
        repository
    );
    for command in tool.commands() {
        source.push_str(&format!("\n[[bin]]\nname = \"{command}\"\n"));
    }
    CrateManifest::from_toml(&source).map_err(ResolverError::from)
}

fn verify_optional_github_digest(
    package: &str,
    published: Option<&str>,
    actual: &Sha256Digest,
) -> Result<(), ResolverError> {
    let Some(published) = published else {
        return Ok(());
    };
    let raw = published.strip_prefix("sha256:").unwrap_or(published);
    let expected = Sha256Digest::new(raw.to_owned()).map_err(|_| ResolverError::InvalidDigest {
        package: package.to_owned(),
        digest: published.to_owned(),
    })?;
    if &expected == actual {
        return Ok(());
    }
    Err(ResolverError::ArtifactChecksumMismatch {
        url: package.to_owned(),
        expected: expected.to_string(),
        actual: actual.to_string(),
    })
}

fn parse_sidecar_digest(source: &[u8], package: &str) -> Result<Sha256Digest, ResolverError> {
    let text = String::from_utf8_lossy(source);
    let digest = text
        .split_whitespace()
        .map(|word| word.strip_prefix("sha256:").unwrap_or(word))
        .find(|word| word.len() == 64 && word.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| ResolverError::MissingProviderChecksum {
            package: package.to_owned(),
        })?;
    Sha256Digest::new(digest.to_ascii_lowercase()).map_err(|_| ResolverError::InvalidDigest {
        package: package.to_owned(),
        digest: digest.to_owned(),
    })
}
