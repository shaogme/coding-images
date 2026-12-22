use std::{collections::BTreeMap, slice::from_ref};

use futures_util::{StreamExt, TryStreamExt, stream};
use rust_tool_config::{Config, ToolKind};
use rust_tool_lock::{Lockfile, ToolLock};
use rust_tool_model::{ArtifactTriple, ToolId};

use crate::{error::ResolverError, tool::ToolResolver, toolchains::ToolchainResolver};

struct ToolFilter<'a> {
    tool_id: &'a ToolId,
    artifact_target: Option<&'a ArtifactTriple>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateOptions {
    generated_at: String,
    tool: Option<ToolId>,
    artifact_target: Option<ArtifactTriple>,
    check_only: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateOutcome {
    lockfile: Lockfile,
    changed: bool,
    written: bool,
}

pub(crate) struct UpdateAssembler {
    tools: ToolResolver,
    toolchains: ToolchainResolver,
}

impl UpdateOptions {
    pub fn new(generated_at: impl Into<String>) -> Self {
        Self {
            generated_at: generated_at.into(),
            tool: None,
            artifact_target: None,
            check_only: false,
        }
    }

    pub fn with_tool(mut self, tool: ToolId) -> Self {
        self.tool = Some(tool);
        self
    }

    pub fn with_artifact_target(mut self, target: ArtifactTriple) -> Self {
        self.artifact_target = Some(target);
        self
    }

    pub fn with_check_only(mut self, check_only: bool) -> Self {
        self.check_only = check_only;
        self
    }

    pub fn generated_at(&self) -> &str {
        &self.generated_at
    }

    pub fn tool(&self) -> Option<&ToolId> {
        self.tool.as_ref()
    }

    pub fn artifact_target(&self) -> Option<&ArtifactTriple> {
        self.artifact_target.as_ref()
    }

    pub fn check_only(&self) -> bool {
        self.check_only
    }
}

impl UpdateOutcome {
    pub(crate) fn new(lockfile: Lockfile, changed: bool, written: bool) -> Self {
        Self {
            lockfile,
            changed,
            written,
        }
    }

    pub fn lockfile(&self) -> &Lockfile {
        &self.lockfile
    }

    pub fn changed(&self) -> bool {
        self.changed
    }

    pub fn written(&self) -> bool {
        self.written
    }
}

impl UpdateAssembler {
    pub(crate) fn new(tools: ToolResolver, toolchains: ToolchainResolver) -> Self {
        Self { tools, toolchains }
    }

    pub(crate) async fn resolve(
        &self,
        config: &Config,
        current: Option<&Lockfile>,
        options: &UpdateOptions,
    ) -> Result<Lockfile, ResolverError> {
        match (options.tool(), options.artifact_target()) {
            (Some(tool_id), target) => {
                self.resolve_tool_filter(
                    config,
                    current,
                    options,
                    ToolFilter {
                        tool_id,
                        artifact_target: target,
                    },
                )
                .await
            }
            (None, Some(target)) => self.resolve_partial(config, current, options, target).await,
            (None, None) => self.resolve_full(config, options).await,
        }
    }

    async fn resolve_full(
        &self,
        config: &Config,
        options: &UpdateOptions,
    ) -> Result<Lockfile, ResolverError> {
        let toolchains = self.toolchains.resolve_all(config).await?;
        let tools = stream::iter(config.tools().iter().map(|(tool_id, tool)| async move {
            let lock = self
                .tools
                .resolve(
                    tool_id,
                    tool,
                    tool.targets(),
                    config.binstall_metadata_version(),
                )
                .await?;
            Ok::<_, ResolverError>((tool_id.clone(), lock))
        }))
        .buffer_unordered(config.download_concurrency())
        .try_collect::<BTreeMap<_, _>>()
        .await?;
        let lock = Lockfile::new(config, options.generated_at(), toolchains, tools);
        lock.validate(config)?;
        Ok(lock)
    }

    async fn resolve_partial(
        &self,
        config: &Config,
        current: Option<&Lockfile>,
        options: &UpdateOptions,
        target: &ArtifactTriple,
    ) -> Result<Lockfile, ResolverError> {
        let current = current.ok_or(ResolverError::PartialUpdateRequiresLock)?;
        current.validate(config)?;
        let target_is_configured = config
            .tools()
            .values()
            .any(|tool| tool.targets().contains(target));
        if !target_is_configured {
            return Err(ResolverError::UnconfiguredArtifactTarget {
                target: target.to_string(),
            });
        }

        let resolved_tools = stream::iter(
            config
                .tools()
                .iter()
                .filter(|(_, tool)| tool.targets().contains(target))
                .map(|(tool_id, tool)| async move {
                    let resolved = self
                        .tools
                        .resolve(
                            tool_id,
                            tool,
                            from_ref(target),
                            config.binstall_metadata_version(),
                        )
                        .await?;
                    Ok::<_, ResolverError>((tool_id.clone(), resolved))
                }),
        )
        .buffer_unordered(config.download_concurrency())
        .try_collect::<Vec<_>>()
        .await?;
        let mut tools = current.tools().clone();
        for (tool_id, resolved) in resolved_tools {
            let previous = current
                .tools()
                .get(&tool_id)
                .expect("validated lock has every configured tool");
            Self::ensure_partial_metadata_matches(&tool_id, previous, &resolved)?;
            tools.insert(
                tool_id.clone(),
                Self::merge_partial_tool(&tool_id, previous, resolved, target)?,
            );
        }
        let toolchains = self.toolchains.resolve_all(config).await?;
        let lock = Lockfile::new(config, options.generated_at(), toolchains, tools);
        lock.validate(config)?;
        Ok(lock)
    }

    async fn resolve_tool_filter(
        &self,
        config: &Config,
        current: Option<&Lockfile>,
        options: &UpdateOptions,
        filter: ToolFilter<'_>,
    ) -> Result<Lockfile, ResolverError> {
        let current = current.ok_or(ResolverError::PartialUpdateRequiresLock)?;
        current.validate(config)?;
        let tool =
            config
                .tools()
                .get(filter.tool_id)
                .ok_or_else(|| ResolverError::UnconfiguredTool {
                    tool: filter.tool_id.to_string(),
                })?;
        let resolved = if let Some(target) = filter.artifact_target {
            if !tool.targets().contains(target) {
                return Err(ResolverError::UnconfiguredArtifactTarget {
                    target: target.to_string(),
                });
            }
            let resolved = self
                .tools
                .resolve(
                    filter.tool_id,
                    tool,
                    from_ref(target),
                    config.binstall_metadata_version(),
                )
                .await?;
            let previous = current
                .tools()
                .get(filter.tool_id)
                .expect("validated lock has every configured tool");
            Self::ensure_partial_metadata_matches(filter.tool_id, previous, &resolved)?;
            Self::merge_partial_tool(filter.tool_id, previous, resolved, target)?
        } else {
            self.tools
                .resolve(
                    filter.tool_id,
                    tool,
                    tool.targets(),
                    config.binstall_metadata_version(),
                )
                .await?
        };
        let mut tools = current.tools().clone();
        tools.insert(filter.tool_id.clone(), resolved);
        let toolchains = self.toolchains.resolve_all(config).await?;
        let lock = Lockfile::new(config, options.generated_at(), toolchains, tools);
        lock.validate(config)?;
        Ok(lock)
    }

    pub(crate) fn has_same_lock_content(current: &Lockfile, updated: &Lockfile) -> bool {
        current.config_digest() == updated.config_digest()
            && current.host_targets() == updated.host_targets()
            && current.toolchains() == updated.toolchains()
            && current.tools() == updated.tools()
    }

    fn ensure_partial_metadata_matches(
        tool_id: &ToolId,
        previous: &ToolLock,
        resolved: &ToolLock,
    ) -> Result<(), ResolverError> {
        if previous.version != resolved.version {
            return Err(ResolverError::PartialVersionChanged {
                tool: tool_id.to_string(),
                locked: previous.version.to_string(),
                resolved: resolved.version.to_string(),
            });
        }
        if previous.provider == ToolKind::GithubRelease
            && previous.release_tag != resolved.release_tag
        {
            return Err(ResolverError::PartialReleaseChanged {
                tool: tool_id.to_string(),
                locked: previous.release_tag.clone().unwrap_or_default(),
                resolved: resolved.release_tag.clone().unwrap_or_default(),
            });
        }
        if matches!(
            (&previous.crate_checksum, &resolved.crate_checksum),
            (Some(locked), Some(current)) if locked != current
        ) {
            return Err(ResolverError::CrateChecksumChanged {
                tool: tool_id.to_string(),
            });
        }
        Ok(())
    }

    fn merge_partial_tool(
        tool_id: &ToolId,
        previous: &ToolLock,
        resolved: ToolLock,
        target: &ArtifactTriple,
    ) -> Result<ToolLock, ResolverError> {
        let mut artifacts = previous.artifacts.clone();
        let resolved_artifact = resolved
            .artifacts
            .get(&target.to_string())
            .cloned()
            .ok_or_else(|| ResolverError::NoPrebuiltArtifact {
                tool: tool_id.to_string(),
                package: resolved
                    .crate_name
                    .clone()
                    .or_else(|| previous.crate_name.clone())
                    .unwrap_or_else(|| tool_id.to_string()),
                version: resolved.version.to_string(),
                target: target.to_string(),
                tried_sources: vec!["resolved tool artifact map".to_owned()],
            })?;
        artifacts.insert(target.to_string(), resolved_artifact);
        let crate_checksum = previous
            .crate_checksum
            .clone()
            .or_else(|| resolved.crate_checksum.clone());
        Ok(ToolLock {
            version: previous.version.clone(),
            provider: previous.provider,
            crate_name: previous.crate_name.clone(),
            crate_checksum,
            repository: previous.repository.clone(),
            release_tag: previous.release_tag.clone(),
            artifacts,
        })
    }
}
