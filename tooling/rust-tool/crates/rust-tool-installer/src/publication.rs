use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    marker::PhantomData,
    path::{Path, PathBuf},
};

use tracing::warn;

use rust_tool_model::CommandId;

use crate::{InstallFileSystem, InstallerError};

pub(crate) struct PublicationRequest<'a> {
    pub(crate) release: &'a Path,
    pub(crate) profile_root: &'a Path,
    pub(crate) prefix: &'a Path,
    pub(crate) release_id: &'a str,
    pub(crate) commands: &'a BTreeSet<CommandId>,
    pub(crate) rustup_home_stage: &'a Path,
    pub(crate) rustup_home: &'a Path,
}

struct PublicationSnapshot {
    current: Option<PathBuf>,
    aliases: BTreeMap<PathBuf, Option<PathBuf>>,
}

pub(crate) struct ProfilePublisher<F>(PhantomData<F>);

impl<F> ProfilePublisher<F>
where
    F: InstallFileSystem,
{
    pub(crate) fn ensure_release_commands(
        filesystem: &F,
        release: &Path,
        commands: &BTreeSet<CommandId>,
    ) -> Result<(), InstallerError> {
        for command in commands {
            let path = release.join("bin").join(command.as_str());
            if !filesystem.is_executable(&path)? {
                return Err(InstallerError::Verification {
                    command: command.to_string(),
                    message: format!("`{}` is missing or not executable", path.display()),
                });
            }
        }
        Ok(())
    }

    pub(crate) fn preflight_aliases(
        filesystem: &F,
        prefix: &Path,
        profile_root: &Path,
        commands: &BTreeSet<CommandId>,
    ) -> Result<(), InstallerError> {
        let bin_directory = prefix.join("bin");
        filesystem.create_directory(&bin_directory)?;
        for command in commands {
            let path = bin_directory.join(command.as_str());
            if filesystem.path_exists(&path)? {
                let expected = profile_root.join("current/bin").join(command.as_str());
                if !filesystem.is_symlink(&path)? {
                    return Err(InstallerError::ForeignCommandPath { path });
                }
                let target = filesystem.read_link(&path)?;
                if target != expected && !Self::is_managed_alias_target(prefix, command, &target) {
                    return Err(InstallerError::ForeignCommandPath { path });
                }
            }
        }
        if filesystem.path_exists(&profile_root.join("current"))?
            && !filesystem.is_symlink(&profile_root.join("current"))?
        {
            return Err(InstallerError::ForeignCommandPath {
                path: profile_root.join("current"),
            });
        }
        Ok(())
    }

    fn is_managed_alias_target(prefix: &Path, command: &CommandId, target: &Path) -> bool {
        let managed_root = prefix.join("opt/rust-tools/profiles");
        target.starts_with(managed_root)
            && target
                .file_name()
                .is_some_and(|name| name == command.as_str())
            && target
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "bin")
            && target
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .is_some_and(|name| name == "current")
    }

    pub(crate) fn publish(
        filesystem: &F,
        request: &PublicationRequest<'_>,
    ) -> Result<(), InstallerError> {
        Self::ensure_release_commands(filesystem, request.release, request.commands)?;
        let current = request.profile_root.join("current");
        let temporary_current = request
            .profile_root
            .join(format!(".current-{}", request.release_id));
        let bin_directory = request.prefix.join("bin");
        let managed_aliases =
            Self::managed_aliases(filesystem, &bin_directory, request.profile_root)?;
        let requested_aliases = request
            .commands
            .iter()
            .map(|command| bin_directory.join(command.as_str()))
            .collect::<BTreeSet<_>>();
        let mut affected_aliases = managed_aliases.clone();
        affected_aliases.extend(requested_aliases.iter().cloned());
        let mut alias_snapshots = BTreeMap::new();
        for alias in &affected_aliases {
            let previous = if filesystem.path_exists(alias)? {
                if !filesystem.is_symlink(alias)? {
                    return Err(InstallerError::ForeignCommandPath {
                        path: alias.clone(),
                    });
                }
                Some(filesystem.read_link(alias)?)
            } else {
                None
            };
            alias_snapshots.insert(alias.clone(), previous);
        }
        let previous_current = if filesystem.path_exists(&current)? {
            if !filesystem.is_symlink(&current)? {
                return Err(InstallerError::ForeignCommandPath { path: current });
            }
            Some(filesystem.read_link(&current)?)
        } else {
            None
        };
        let snapshot = PublicationSnapshot {
            current: previous_current,
            aliases: alias_snapshots,
        };

        let mut temporary_links = Vec::new();
        let current_target = Path::new("releases").join(request.release_id);
        Self::prepare_symlink(filesystem, &current_target, &temporary_current)?;
        temporary_links.push(temporary_current.clone());
        let mut prepared_aliases = Vec::new();
        for command in request.commands {
            let alias = bin_directory.join(command.as_str());
            let link_target = request
                .profile_root
                .join("current/bin")
                .join(command.as_str());
            let temporary = bin_directory.join(format!(
                ".rust-tool-{}-{}",
                request.release_id,
                command.as_str()
            ));
            if let Err(error) = Self::prepare_symlink(filesystem, &link_target, &temporary) {
                Self::remove_temporary_links(filesystem, &temporary_links);
                return Err(error);
            }
            temporary_links.push(temporary.clone());
            prepared_aliases.push((temporary, alias));
        }
        let rustup_backup = match Self::stage_rustup_home(filesystem, request) {
            Ok(backup) => backup,
            Err(error) => {
                let cleanup_errors = Self::remove_temporary_links(filesystem, &temporary_links);
                if cleanup_errors.is_empty() {
                    return Err(error);
                }
                return Err(InstallerError::Verification {
                    command: "profile publication".to_owned(),
                    message: format!(
                        "Rustup home staging failed: {error}; temporary link cleanup failed: {}",
                        cleanup_errors.join("; ")
                    ),
                });
            }
        };
        let publish_result = (|| {
            for (temporary, alias) in &prepared_aliases {
                filesystem.rename(temporary, alias)?;
            }
            for alias in managed_aliases.difference(&requested_aliases) {
                filesystem.remove_file(alias)?;
            }
            filesystem.rename(&temporary_current, &current)
        })();
        if let Err(error) = publish_result {
            let mut rollback_errors = Self::remove_temporary_links(filesystem, &temporary_links);
            rollback_errors.extend(Self::rollback_publication(
                filesystem,
                &current,
                request.release_id,
                &snapshot,
            ));
            rollback_errors.extend(Self::rollback_rustup_home(
                filesystem,
                request.rustup_home,
                rustup_backup,
            ));
            if rollback_errors.is_empty() {
                return Err(error);
            }
            return Err(InstallerError::Verification {
                command: "profile publication".to_owned(),
                message: format!(
                    "publication failed: {error}; rollback failed: {}",
                    rollback_errors.join("; ")
                ),
            });
        }
        if let Some(backup) = rustup_backup
            && let Err(error) = filesystem.remove_directory(&backup)
        {
            warn!(path = %backup.display(), %error, "could not remove previous Rustup home after publication");
        }
        Ok(())
    }

    fn stage_rustup_home(
        filesystem: &F,
        request: &PublicationRequest<'_>,
    ) -> Result<Option<PathBuf>, InstallerError> {
        if request.rustup_home_stage.parent() != Some(request.rustup_home) {
            return Err(InstallerError::Verification {
                command: "Rustup home publication".to_owned(),
                message: "staged Rustup home must be inside its destination filesystem".to_owned(),
            });
        }
        if !filesystem.directory_exists(request.rustup_home_stage)? {
            return Err(InstallerError::Verification {
                command: "Rustup home publication".to_owned(),
                message: format!(
                    "staged Rustup home `{}` is missing",
                    request.rustup_home_stage.display()
                ),
            });
        }
        if filesystem.is_symlink(request.rustup_home)?
            || !filesystem.directory_exists(request.rustup_home)?
            || filesystem.is_symlink(request.rustup_home_stage)?
        {
            return Err(InstallerError::ForeignCommandPath {
                path: request.rustup_home.to_path_buf(),
            });
        }
        filesystem.set_directory_accessible(request.rustup_home)?;
        let stage_name = request
            .rustup_home_stage
            .file_name()
            .expect("temporary Rustup stage has a file name");
        let entries = filesystem.read_directory(request.rustup_home)?;
        let staged_entries = filesystem.read_directory(request.rustup_home_stage)?;
        let backup = filesystem
            .create_temporary_directory(request.rustup_home, ".rust-tool-rustup-backup-")?;
        let backup_name = backup
            .file_name()
            .expect("temporary Rustup backup has a file name");
        let previous_entries = entries
            .into_iter()
            .filter(|name| name.as_os_str() != stage_name && name.as_os_str() != backup_name)
            .collect::<Vec<_>>();
        let mut moved_previous = Vec::new();
        for name in &previous_entries {
            let source = request.rustup_home.join(name);
            let destination = backup.join(name);
            if let Err(error) = filesystem.move_entry(&source, &destination) {
                let mut rollback_errors = match filesystem.path_exists(&destination) {
                    Ok(true) => vec![format!(
                        "incomplete Rustup home backup preserved at `{}`",
                        destination.display()
                    )],
                    Ok(false) => Vec::new(),
                    Err(error) => vec![error.to_string()],
                };
                rollback_errors.extend(Self::restore_entries(
                    filesystem,
                    &backup,
                    request.rustup_home,
                    &moved_previous,
                ));
                return Err(Self::finish_rustup_stage_rollback(
                    filesystem,
                    error,
                    &backup,
                    rollback_errors,
                ));
            }
            moved_previous.push(name.clone());
        }

        let mut moved_staged = Vec::new();
        for name in staged_entries {
            if let Err(error) = filesystem.rename(
                &request.rustup_home_stage.join(&name),
                &request.rustup_home.join(&name),
            ) {
                let mut rollback_errors =
                    Self::remove_entries(filesystem, request.rustup_home, &moved_staged);
                rollback_errors.extend(Self::restore_entries(
                    filesystem,
                    &backup,
                    request.rustup_home,
                    &moved_previous,
                ));
                return Err(Self::finish_rustup_stage_rollback(
                    filesystem,
                    error,
                    &backup,
                    rollback_errors,
                ));
            }
            moved_staged.push(name);
        }
        if let Err(error) = filesystem.remove_directory(request.rustup_home_stage) {
            let mut rollback_errors =
                Self::remove_entries(filesystem, request.rustup_home, &moved_staged);
            rollback_errors.extend(Self::restore_entries(
                filesystem,
                &backup,
                request.rustup_home,
                &moved_previous,
            ));
            return Err(Self::finish_rustup_stage_rollback(
                filesystem,
                error,
                &backup,
                rollback_errors,
            ));
        }
        Ok(Some(backup))
    }

    fn rollback_rustup_home(
        filesystem: &F,
        rustup_home: &Path,
        previous: Option<PathBuf>,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        let backup_name = previous.as_deref().and_then(Path::file_name);
        match filesystem.read_directory(rustup_home) {
            Ok(entries) => {
                for name in entries {
                    if backup_name.is_some_and(|backup| name.as_os_str() == backup) {
                        continue;
                    }
                    if let Err(error) = Self::remove_entry(filesystem, &rustup_home.join(name)) {
                        errors.push(error.to_string());
                    }
                }
            }
            Err(error) => errors.push(error.to_string()),
        }
        if let Some(previous) = previous {
            match filesystem.read_directory(&previous) {
                Ok(entries) => {
                    for name in entries {
                        if let Err(error) =
                            filesystem.rename(&previous.join(&name), &rustup_home.join(&name))
                        {
                            errors.push(error.to_string());
                        }
                    }
                }
                Err(error) => errors.push(error.to_string()),
            }
            if errors.is_empty()
                && let Err(error) = filesystem.remove_directory(&previous)
            {
                errors.push(error.to_string());
            }
        }
        errors
    }

    fn finish_rustup_stage_rollback(
        filesystem: &F,
        error: InstallerError,
        backup: &Path,
        mut rollback_errors: Vec<String>,
    ) -> InstallerError {
        if rollback_errors.is_empty()
            && let Err(cleanup_error) = filesystem.remove_directory(backup)
        {
            rollback_errors.push(cleanup_error.to_string());
        }
        if rollback_errors.is_empty() {
            error
        } else {
            InstallerError::Verification {
                command: "Rustup home publication".to_owned(),
                message: format!(
                    "publication failed: {error}; rollback failed: {}; previous home is preserved at `{}`",
                    rollback_errors.join("; "),
                    backup.display()
                ),
            }
        }
    }

    fn restore_entries(
        filesystem: &F,
        backup: &Path,
        destination: &Path,
        entries: &[OsString],
    ) -> Vec<String> {
        let mut errors = Vec::new();
        for name in entries {
            if let Err(error) = filesystem.rename(&backup.join(name), &destination.join(name)) {
                errors.push(error.to_string());
            }
        }
        errors
    }

    fn remove_entries(filesystem: &F, root: &Path, entries: &[OsString]) -> Vec<String> {
        let mut errors = Vec::new();
        for name in entries {
            if let Err(error) = Self::remove_entry(filesystem, &root.join(name)) {
                errors.push(error.to_string());
            }
        }
        errors
    }

    fn remove_entry(filesystem: &F, path: &Path) -> Result<(), InstallerError> {
        if filesystem.is_symlink(path)? {
            filesystem.remove_file(path)
        } else if filesystem.directory_exists(path)? {
            filesystem.remove_directory(path)
        } else if filesystem.path_exists(path)? {
            filesystem.remove_file(path)
        } else {
            Ok(())
        }
    }

    fn managed_aliases(
        filesystem: &F,
        bin_directory: &Path,
        profile_root: &Path,
    ) -> Result<BTreeSet<PathBuf>, InstallerError> {
        let mut aliases = BTreeSet::new();
        let current_bin = profile_root.join("current/bin");
        for name in filesystem.read_directory(bin_directory)? {
            let alias = bin_directory.join(&name);
            if filesystem.is_symlink(&alias)?
                && filesystem.read_link(&alias)? == current_bin.join(name)
            {
                aliases.insert(alias);
            }
        }
        Ok(aliases)
    }

    fn prepare_symlink(
        filesystem: &F,
        target: &Path,
        temporary: &Path,
    ) -> Result<(), InstallerError> {
        if filesystem.path_exists(temporary)? {
            if !filesystem.is_symlink(temporary)? {
                return Err(InstallerError::ForeignCommandPath {
                    path: temporary.to_path_buf(),
                });
            }
            filesystem.remove_file(temporary)?;
        }
        filesystem.create_symlink(target, temporary)
    }

    fn remove_temporary_links(filesystem: &F, paths: &[PathBuf]) -> Vec<String> {
        let mut errors = Vec::new();
        for path in paths {
            match filesystem.path_exists(path) {
                Ok(true) => match filesystem.is_symlink(path) {
                    Ok(true) => {
                        if let Err(error) = filesystem.remove_file(path) {
                            errors.push(error.to_string());
                        }
                    }
                    Ok(false) => errors.push(format!(
                        "temporary publication path `{}` is not a symlink",
                        path.display()
                    )),
                    Err(error) => errors.push(error.to_string()),
                },
                Ok(false) => {}
                Err(error) => errors.push(error.to_string()),
            }
        }
        errors
    }

    fn rollback_publication(
        filesystem: &F,
        current: &Path,
        release_id: &str,
        snapshot: &PublicationSnapshot,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        for (index, (alias, target)) in snapshot.aliases.iter().enumerate() {
            if let Err(error) = Self::restore_symlink(
                filesystem,
                alias,
                target.as_deref(),
                &alias
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(format!(".rust-tool-rollback-{release_id}-{index}")),
            ) {
                errors.push(error.to_string());
            }
        }
        if let Err(error) = Self::restore_symlink(
            filesystem,
            current,
            snapshot.current.as_deref(),
            &current
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(format!(".rust-tool-rollback-current-{release_id}")),
        ) {
            errors.push(error.to_string());
        }
        errors
    }

    fn restore_symlink(
        filesystem: &F,
        destination: &Path,
        target: Option<&Path>,
        temporary: &Path,
    ) -> Result<(), InstallerError> {
        let Some(target) = target else {
            if filesystem.path_exists(destination)? {
                if !filesystem.is_symlink(destination)? {
                    return Err(InstallerError::ForeignCommandPath {
                        path: destination.to_path_buf(),
                    });
                }
                filesystem.remove_file(destination)?;
            }
            return Ok(());
        };
        Self::prepare_symlink(filesystem, target, temporary)?;
        filesystem.rename(temporary, destination)
    }
}
