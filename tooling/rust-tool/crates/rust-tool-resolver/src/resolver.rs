use std::{path::Path, sync::Arc};

use rust_tool_config::Config;
use rust_tool_lock::Lockfile;
use rust_tool_net::HttpClient;

use crate::{
    error::ResolverError,
    sources::HttpSource,
    tool::ToolResolver,
    toolchains::ToolchainResolver,
    update::{UpdateAssembler, UpdateOptions, UpdateOutcome},
};

pub struct Resolver {
    assembler: UpdateAssembler,
}

impl Resolver {
    pub fn new(client: Arc<HttpClient>) -> Self {
        let source = HttpSource::new(client);
        let tools = ToolResolver::new(source.clone());
        let toolchains = ToolchainResolver::new(source);
        Self {
            assembler: UpdateAssembler::new(tools, toolchains),
        }
    }

    pub async fn resolve_update(
        &self,
        config: &Config,
        current: Option<&Lockfile>,
        options: &UpdateOptions,
    ) -> Result<Lockfile, ResolverError> {
        self.assembler.resolve(config, current, options).await
    }

    pub async fn update_file(
        &self,
        config: &Config,
        path: impl AsRef<Path>,
        options: &UpdateOptions,
    ) -> Result<UpdateOutcome, ResolverError> {
        let path = path.as_ref();
        let current = if path.exists() {
            Some(Lockfile::read(path)?)
        } else {
            None
        };
        if options.check_only() && current.is_none() {
            return Err(ResolverError::MissingLockForCheck);
        }
        let updated = self
            .assembler
            .resolve(config, current.as_ref(), options)
            .await?;
        let changed = current
            .as_ref()
            .is_none_or(|lock| !UpdateAssembler::has_same_lock_content(lock, &updated));
        if options.check_only() {
            if changed {
                return Err(ResolverError::LockOutOfDate);
            }
            return Ok(UpdateOutcome::new(updated, false, false));
        }
        updated.write_atomic(path)?;
        Ok(UpdateOutcome::new(updated, changed, true))
    }

    pub async fn check_file(
        &self,
        config: &Config,
        path: impl AsRef<Path>,
        options: &UpdateOptions,
    ) -> Result<UpdateOutcome, ResolverError> {
        let check_options = options.clone().with_check_only(true);
        self.update_file(config, path, &check_options).await
    }
}
