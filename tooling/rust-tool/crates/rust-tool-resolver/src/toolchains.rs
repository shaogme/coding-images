use std::collections::BTreeMap;

use hex::encode;
use rust_tool_config::{
    Config, ToolchainComponent as ConfigComponent, ToolchainConfig, ToolchainTrack,
};
use rust_tool_lock::{LockedComponent, ToolchainHostLock, ToolchainLock};
use rust_tool_model::{
    Sha256Digest, TargetTriple, ToolchainComponent as DistComponent, ToolchainId,
};
use rust_tool_rust_dist::{ComponentArtifact, RustDistManifest, RustDistPlan};
use sha2::{Digest, Sha256};
use tracing::debug;

use crate::{error::ResolverError, sources::HttpSource};

pub(crate) struct ToolchainResolver {
    source: HttpSource,
}

struct ManifestData {
    checksum: Sha256Digest,
    manifest: RustDistManifest,
}

impl ToolchainResolver {
    pub(crate) fn new(source: HttpSource) -> Self {
        Self { source }
    }

    pub(crate) async fn resolve_all(
        &self,
        config: &Config,
    ) -> Result<BTreeMap<ToolchainId, ToolchainLock>, ResolverError> {
        let mut locks = BTreeMap::new();
        for (toolchain_id, toolchain) in config.toolchains() {
            let lock = self.resolve_one(toolchain_id, toolchain, config).await?;
            locks.insert(toolchain_id.clone(), lock);
        }
        Ok(locks)
    }

    async fn resolve_one(
        &self,
        toolchain_id: &ToolchainId,
        toolchain: &ToolchainConfig,
        config: &Config,
    ) -> Result<ToolchainLock, ResolverError> {
        let channel = match toolchain.track() {
            ToolchainTrack::Stable => "stable",
            ToolchainTrack::Nightly => "nightly",
        };
        let channel_url = channel_manifest_url(channel);
        let channel_bytes = self.source.rust_dist_manifest(&channel_url).await?;
        let channel_text = String::from_utf8_lossy(&channel_bytes).into_owned();
        let channel_manifest = RustDistManifest::from_toml(&channel_text)?;
        let locked_manifest_url = match toolchain.track() {
            ToolchainTrack::Stable => release_manifest_url(channel_manifest.compiler_version()),
            ToolchainTrack::Nightly => dated_nightly_manifest_url(channel_manifest.date()),
        };
        let raw_manifest = self.source.rust_dist_manifest(&locked_manifest_url).await?;
        let manifest_text = String::from_utf8_lossy(&raw_manifest).into_owned();
        let manifest = RustDistManifest::from_toml(&manifest_text)?;
        if manifest.compiler_version() != channel_manifest.compiler_version()
            || manifest.date() != channel_manifest.date()
        {
            return Err(ResolverError::InvalidVersion {
                package: format!("Rust {channel} distribution manifest"),
                version: manifest.compiler_version().to_owned(),
                reason: "the versioned manifest does not match the channel manifest".to_owned(),
            });
        }
        let manifest_checksum = digest_bytes(&raw_manifest)?;
        let manifest_data = ManifestData {
            checksum: manifest_checksum,
            manifest,
        };
        let mut hosts = BTreeMap::new();
        let mut targets = BTreeMap::new();
        let required_extensions = toolchain
            .components()
            .iter()
            .copied()
            .map(map_component)
            .collect::<Vec<_>>();
        let required_targets = profile_targets(config, toolchain_id);

        for host in config.supported_hosts() {
            let plan = manifest_data.manifest.resolve_for(
                host,
                &required_extensions,
                &required_targets,
            )?;
            let channel_plan =
                channel_manifest.resolve_for(host, &required_extensions, &required_targets)?;
            if plan != channel_plan {
                return Err(ResolverError::InvalidVersion {
                    package: format!("Rust {channel} distribution manifest"),
                    version: channel_manifest.compiler_version().to_owned(),
                    reason: "channel and immutable manifests declare different components"
                        .to_owned(),
                });
            }
            let host_components = self.resolve_host_components(&plan).await?;
            hosts.insert(host.to_string(), host_components);
            self.merge_target_components(&mut targets, &plan).await?;
        }

        let version = match toolchain.track() {
            ToolchainTrack::Stable => manifest_data.manifest.compiler_version().to_owned(),
            ToolchainTrack::Nightly => {
                format!("nightly-{}", manifest_data.manifest.date())
            }
        };
        debug!(toolchain = %toolchain_id, version, "resolved Rust toolchain manifest");
        Ok(ToolchainLock {
            version,
            compiler_version: manifest_data.manifest.compiler_version().to_owned(),
            manifest: LockedComponent {
                url: locked_manifest_url,
                sha256: manifest_data.checksum,
            },
            hosts,
            targets,
        })
    }

    async fn resolve_host_components(
        &self,
        plan: &RustDistPlan,
    ) -> Result<ToolchainHostLock, ResolverError> {
        let mut components = BTreeMap::new();
        for component in plan.host_components() {
            let locked = self.lock_component(component).await?;
            components.insert(Self::lock_component_name(component.package()), locked);
        }
        Ok(ToolchainHostLock { components })
    }

    async fn merge_target_components(
        &self,
        targets: &mut BTreeMap<String, ToolchainHostLock>,
        plan: &RustDistPlan,
    ) -> Result<(), ResolverError> {
        for group in plan.target_components() {
            let mut components = BTreeMap::new();
            for component in group.components() {
                components.insert(
                    component.package().to_owned(),
                    self.lock_component(component).await?,
                );
            }
            let target_name = group.target().to_string();
            let resolved = ToolchainHostLock { components };
            if let Some(previous) = targets.get(&target_name) {
                if previous != &resolved {
                    return Err(ResolverError::InvalidVersion {
                        package: format!("Rust target {target_name}"),
                        version: "inconsistent component records".to_owned(),
                        reason: "target artifacts differ between host plans".to_owned(),
                    });
                }
            } else {
                targets.insert(target_name, resolved);
            }
        }
        Ok(())
    }

    async fn lock_component(
        &self,
        component: &ComponentArtifact,
    ) -> Result<LockedComponent, ResolverError> {
        let actual = self.source.download_digest(component.url()).await?;
        if &actual != component.sha256() {
            return Err(ResolverError::RustComponentChecksumMismatch {
                component: component.package().to_owned(),
                target: component.target().to_owned(),
                expected: component.sha256().to_string(),
                actual: actual.to_string(),
            });
        }
        Ok(LockedComponent {
            url: component.url().to_owned(),
            sha256: actual,
        })
    }

    fn lock_component_name(package: &str) -> String {
        match package {
            "clippy-preview" => "clippy".to_owned(),
            "miri-preview" => "miri".to_owned(),
            "rustfmt-preview" => "rustfmt".to_owned(),
            _ => package.to_owned(),
        }
    }
}

fn map_component(component: ConfigComponent) -> DistComponent {
    match component {
        ConfigComponent::Clippy => DistComponent::Clippy,
        ConfigComponent::Miri => DistComponent::Miri,
        ConfigComponent::RustSrc => DistComponent::RustSrc,
        ConfigComponent::Rustfmt => DistComponent::Rustfmt,
    }
}

fn profile_targets(config: &Config, toolchain_id: &ToolchainId) -> Vec<TargetTriple> {
    let mut targets = BTreeMap::new();
    for profile in config.profiles().values() {
        if profile.toolchains().contains(toolchain_id) {
            for target in profile.rust_targets() {
                targets.insert(target.to_string(), target.clone());
            }
        }
    }
    targets.into_values().collect()
}

fn release_manifest_url(release: &str) -> String {
    format!("https://static.rust-lang.org/dist/channel-rust-{release}.toml")
}

fn channel_manifest_url(channel: &str) -> String {
    format!("https://static.rust-lang.org/dist/channel-rust-{channel}.toml")
}

fn dated_nightly_manifest_url(date: &str) -> String {
    format!("https://static.rust-lang.org/dist/{date}/channel-rust-nightly.toml")
}

fn digest_bytes(bytes: &[u8]) -> Result<Sha256Digest, ResolverError> {
    let mut digest = Sha256::new();
    digest.update(bytes);
    let value = encode(digest.finalize());
    Sha256Digest::new(value).map_err(|_| ResolverError::InvalidDigest {
        package: "Rust distribution manifest".to_owned(),
        digest: "computed digest failed validation".to_owned(),
    })
}
