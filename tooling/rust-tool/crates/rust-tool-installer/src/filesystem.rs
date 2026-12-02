use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, ErrorKind, Read, Seek, Write},
    path::{Path, PathBuf},
};

use async_trait::async_trait;
use tempfile::Builder;
use tokio::{fs::File as AsyncFile, io::AsyncWrite};

use crate::InstallerError;

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

struct TreeEntryMover;

#[async_trait]
pub trait InstallFileSystem: Send + Sync + 'static {
    type DownloadWriter: AsyncWrite + Unpin + Send;
    type Reader: Read + Seek + Send;
    type Writer: Write + Send;

    async fn create_download_file(
        &self,
        path: &Path,
    ) -> Result<Self::DownloadWriter, InstallerError>;

    async fn sync_download_file(
        &self,
        file: &mut Self::DownloadWriter,
        path: &Path,
    ) -> Result<(), InstallerError>;

    fn create_directory(&self, path: &Path) -> Result<(), InstallerError>;

    fn create_temporary_directory(
        &self,
        parent: &Path,
        prefix: &str,
    ) -> Result<PathBuf, InstallerError>;

    fn create_file(&self, path: &Path) -> Result<Self::Writer, InstallerError>;

    fn open_file(&self, path: &Path) -> Result<Self::Reader, InstallerError>;

    fn copy_file(&self, source: &Path, destination: &Path) -> Result<(), InstallerError>;

    fn path_exists(&self, path: &Path) -> Result<bool, InstallerError>;

    fn file_exists(&self, path: &Path) -> Result<bool, InstallerError>;

    fn directory_exists(&self, path: &Path) -> Result<bool, InstallerError>;

    fn read_directory(&self, path: &Path) -> Result<Vec<OsString>, InstallerError>;

    fn set_directory_accessible(&self, path: &Path) -> Result<(), InstallerError>;

    fn set_tree_accessible(&self, path: &Path) -> Result<(), InstallerError>;

    fn is_symlink(&self, path: &Path) -> Result<bool, InstallerError>;

    fn is_executable(&self, path: &Path) -> Result<bool, InstallerError>;

    fn set_executable(&self, path: &Path) -> Result<(), InstallerError>;

    fn read_link(&self, path: &Path) -> Result<PathBuf, InstallerError>;

    fn create_symlink(&self, target: &Path, link: &Path) -> Result<(), InstallerError>;

    fn rename(&self, source: &Path, destination: &Path) -> Result<(), InstallerError>;

    fn move_entry(&self, source: &Path, destination: &Path) -> Result<(), InstallerError>
    where
        Self: Sized,
    {
        TreeEntryMover::move_entry(self, source, destination)
    }

    fn remove_file(&self, path: &Path) -> Result<(), InstallerError>;

    fn remove_directory(&self, path: &Path) -> Result<(), InstallerError>;

    fn sync_file(&self, file: &mut Self::Writer, path: &Path) -> Result<(), InstallerError>;
}

impl TreeEntryMover {
    fn move_entry<F>(
        filesystem: &F,
        source: &Path,
        destination: &Path,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        match filesystem.rename(source, destination) {
            Ok(()) => Ok(()),
            Err(error) if error.is_cross_device() => {
                if let Err(copy_error) = Self::copy_entry(filesystem, source, destination) {
                    return Err(Self::clean_partial_copy(
                        filesystem,
                        destination,
                        copy_error,
                    ));
                }
                if let Err(error) = filesystem.set_tree_accessible(destination) {
                    return Err(Self::clean_partial_copy(filesystem, destination, error));
                }
                Self::remove_entry(filesystem, source)
            }
            Err(error) => Err(error),
        }
    }

    fn copy_entry<F>(
        filesystem: &F,
        source: &Path,
        destination: &Path,
    ) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        if filesystem.is_symlink(source)? {
            let target = filesystem.read_link(source)?;
            filesystem.create_symlink(&target, destination)
        } else if filesystem.directory_exists(source)? {
            filesystem.create_directory(destination)?;
            for name in filesystem.read_directory(source)? {
                Self::copy_entry(filesystem, &source.join(&name), &destination.join(name))?;
            }
            Ok(())
        } else if filesystem.file_exists(source)? {
            filesystem.copy_file(source, destination)
        } else {
            Err(InstallerError::Verification {
                command: "Rustup home publication".to_owned(),
                message: format!(
                    "cannot copy unsupported Rustup home entry `{}`",
                    source.display()
                ),
            })
        }
    }

    fn clean_partial_copy<F>(
        filesystem: &F,
        destination: &Path,
        copy_error: InstallerError,
    ) -> InstallerError
    where
        F: InstallFileSystem,
    {
        match Self::remove_entry(filesystem, destination) {
            Ok(()) => copy_error,
            Err(cleanup_error) => InstallerError::Verification {
                command: "Rustup home publication".to_owned(),
                message: format!(
                    "copy failed: {copy_error}; partial backup cleanup failed: {cleanup_error}"
                ),
            },
        }
    }

    fn remove_entry<F>(filesystem: &F, path: &Path) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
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
}

#[derive(Clone, Copy, Debug, Default)]
pub struct OsInstallFileSystem;

impl OsInstallFileSystem {
    fn io(path: &Path, error: io::Error) -> InstallerError {
        InstallerError::io(path, error)
    }
}

#[async_trait]
impl InstallFileSystem for OsInstallFileSystem {
    type DownloadWriter = AsyncFile;
    type Reader = File;
    type Writer = File;

    async fn create_download_file(
        &self,
        path: &Path,
    ) -> Result<Self::DownloadWriter, InstallerError> {
        AsyncFile::create(path)
            .await
            .map_err(|error| Self::io(path, error))
    }

    async fn sync_download_file(
        &self,
        file: &mut Self::DownloadWriter,
        path: &Path,
    ) -> Result<(), InstallerError> {
        file.sync_all().await.map_err(|error| Self::io(path, error))
    }

    fn create_directory(&self, path: &Path) -> Result<(), InstallerError> {
        fs::create_dir_all(path).map_err(|error| Self::io(path, error))
    }

    fn create_temporary_directory(
        &self,
        parent: &Path,
        prefix: &str,
    ) -> Result<PathBuf, InstallerError> {
        let directory = Builder::new()
            .prefix(prefix)
            .tempdir_in(parent)
            .map_err(|error| Self::io(parent, error))?;
        #[cfg(unix)]
        fs::set_permissions(directory.path(), Permissions::from_mode(0o755))
            .map_err(|error| Self::io(directory.path(), error))?;
        Ok(directory.keep())
    }

    fn create_file(&self, path: &Path) -> Result<Self::Writer, InstallerError> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| Self::io(path, error))
    }

    fn open_file(&self, path: &Path) -> Result<Self::Reader, InstallerError> {
        File::open(path).map_err(|error| Self::io(path, error))
    }

    fn copy_file(&self, source: &Path, destination: &Path) -> Result<(), InstallerError> {
        fs::copy(source, destination)
            .map(|_| ())
            .map_err(|error| Self::io(destination, error))
    }

    fn path_exists(&self, path: &Path) -> Result<bool, InstallerError> {
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(Self::io(path, error)),
        }
    }

    fn file_exists(&self, path: &Path) -> Result<bool, InstallerError> {
        fs::metadata(path)
            .map(|metadata| metadata.is_file())
            .or_else(|error| {
                if error.kind() == ErrorKind::NotFound {
                    Ok(false)
                } else {
                    Err(error)
                }
            })
            .map_err(|error| Self::io(path, error))
    }

    fn directory_exists(&self, path: &Path) -> Result<bool, InstallerError> {
        fs::metadata(path)
            .map(|metadata| metadata.is_dir())
            .or_else(|error| {
                if error.kind() == ErrorKind::NotFound {
                    Ok(false)
                } else {
                    Err(error)
                }
            })
            .map_err(|error| Self::io(path, error))
    }

    fn read_directory(&self, path: &Path) -> Result<Vec<OsString>, InstallerError> {
        fs::read_dir(path)
            .map_err(|error| Self::io(path, error))?
            .map(|entry| {
                entry
                    .map(|entry| entry.file_name())
                    .map_err(|error| Self::io(path, error))
            })
            .collect()
    }

    fn set_directory_accessible(&self, path: &Path) -> Result<(), InstallerError> {
        #[cfg(unix)]
        {
            fs::set_permissions(path, Permissions::from_mode(0o755))
                .map_err(|error| Self::io(path, error))
        }
        #[cfg(not(unix))]
        {
            self.directory_exists(path).and_then(|exists| {
                if exists {
                    Ok(())
                } else {
                    Err(InstallerError::io(
                        path,
                        io::Error::new(ErrorKind::NotFound, "directory is missing"),
                    ))
                }
            })
        }
    }

    fn set_tree_accessible(&self, path: &Path) -> Result<(), InstallerError> {
        #[cfg(unix)]
        {
            let metadata = fs::symlink_metadata(path).map_err(|error| Self::io(path, error))?;
            if metadata.file_type().is_symlink() {
                return Ok(());
            }
            if metadata.is_dir() {
                fs::set_permissions(path, Permissions::from_mode(0o755))
                    .map_err(|error| Self::io(path, error))?;
                for entry in fs::read_dir(path).map_err(|error| Self::io(path, error))? {
                    let entry = entry.map_err(|error| Self::io(path, error))?;
                    self.set_tree_accessible(&entry.path())?;
                }
                Ok(())
            } else if metadata.is_file() {
                let mode = if metadata.permissions().mode() & 0o111 == 0 {
                    0o644
                } else {
                    0o755
                };
                fs::set_permissions(path, Permissions::from_mode(mode))
                    .map_err(|error| Self::io(path, error))
            } else {
                Ok(())
            }
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(InstallerError::UnsupportedPlatform)
        }
    }

    fn is_symlink(&self, path: &Path) -> Result<bool, InstallerError> {
        fs::symlink_metadata(path)
            .map(|metadata| metadata.file_type().is_symlink())
            .or_else(|error| {
                if error.kind() == ErrorKind::NotFound {
                    Ok(false)
                } else {
                    Err(error)
                }
            })
            .map_err(|error| Self::io(path, error))
    }

    fn is_executable(&self, path: &Path) -> Result<bool, InstallerError> {
        #[cfg(unix)]
        {
            fs::metadata(path)
                .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
                .map_err(|error| Self::io(path, error))
        }
        #[cfg(not(unix))]
        {
            self.file_exists(path)
        }
    }

    fn set_executable(&self, path: &Path) -> Result<(), InstallerError> {
        #[cfg(unix)]
        {
            fs::set_permissions(path, Permissions::from_mode(0o755))
                .map_err(|error| Self::io(path, error))
        }
        #[cfg(not(unix))]
        {
            self.file_exists(path).and_then(|exists| {
                if exists {
                    Ok(())
                } else {
                    Err(InstallerError::io(
                        path,
                        io::Error::new(ErrorKind::NotFound, "file is missing"),
                    ))
                }
            })
        }
    }

    fn read_link(&self, path: &Path) -> Result<PathBuf, InstallerError> {
        fs::read_link(path).map_err(|error| Self::io(path, error))
    }

    fn create_symlink(&self, target: &Path, link: &Path) -> Result<(), InstallerError> {
        #[cfg(unix)]
        {
            symlink(target, link).map_err(|error| Self::io(link, error))
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            Err(InstallerError::UnsupportedPlatform)
        }
    }

    fn rename(&self, source: &Path, destination: &Path) -> Result<(), InstallerError> {
        fs::rename(source, destination).map_err(|error| Self::io(destination, error))
    }

    fn remove_file(&self, path: &Path) -> Result<(), InstallerError> {
        fs::remove_file(path).map_err(|error| Self::io(path, error))
    }

    fn remove_directory(&self, path: &Path) -> Result<(), InstallerError> {
        fs::remove_dir_all(path).map_err(|error| Self::io(path, error))
    }

    fn sync_file(&self, file: &mut Self::Writer, path: &Path) -> Result<(), InstallerError> {
        file.sync_all().map_err(|error| Self::io(path, error))
    }
}
