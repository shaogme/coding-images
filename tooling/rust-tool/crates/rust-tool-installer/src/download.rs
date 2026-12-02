use std::{
    io::Read,
    path::{Path, PathBuf},
};

use hex::encode;
use rust_tool_model::Sha256Digest;
use rust_tool_net::HttpClient;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::{InstallFileSystem, InstallerError};

pub(crate) struct ArtifactDownloader<'a, F> {
    client: &'a HttpClient,
    filesystem: &'a F,
}

impl<'a, F> ArtifactDownloader<'a, F>
where
    F: InstallFileSystem,
{
    pub(crate) fn new(client: &'a HttpClient, filesystem: &'a F) -> Self {
        Self { client, filesystem }
    }

    pub(crate) async fn fetch(
        &self,
        url: &str,
        expected: &Sha256Digest,
        destination: &Path,
    ) -> Result<(), InstallerError> {
        if let Some(parent) = destination.parent() {
            self.filesystem.create_directory(parent)?;
        }
        let mut guard = DownloadGuard::new(self.filesystem, destination.to_path_buf());
        let mut writer = self.filesystem.create_download_file(destination).await?;
        let written = self.client.download_to(url, &mut writer).await?;
        writer
            .flush()
            .await
            .map_err(|error| InstallerError::io(destination, error))?;
        self.filesystem
            .sync_download_file(&mut writer, destination)
            .await?;
        drop(writer);
        if written == 0 {
            return Err(InstallerError::EmptyArtifact {
                url: url.to_owned(),
            });
        }
        let mut reader = self.filesystem.open_file(destination)?;
        let actual = Self::digest(&mut reader, url)?;
        if actual != expected.as_str() {
            return Err(InstallerError::ChecksumMismatch {
                url: url.to_owned(),
                expected: expected.to_string(),
                actual,
            });
        }
        guard.commit();
        Ok(())
    }

    fn digest(reader: &mut impl Read, url: &str) -> Result<String, InstallerError> {
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let count = reader
                .read(&mut buffer)
                .map_err(|error| InstallerError::io(url, error))?;
            if count == 0 {
                return Ok(encode(hasher.finalize()));
            }
            hasher.update(&buffer[..count]);
        }
    }
}

struct DownloadGuard<'a, F: InstallFileSystem> {
    filesystem: &'a F,
    path: PathBuf,
    verified: bool,
}

impl<'a, F> DownloadGuard<'a, F>
where
    F: InstallFileSystem,
{
    fn new(filesystem: &'a F, path: PathBuf) -> Self {
        Self {
            filesystem,
            path,
            verified: false,
        }
    }

    fn commit(&mut self) {
        self.verified = true;
    }
}

impl<F> Drop for DownloadGuard<'_, F>
where
    F: InstallFileSystem,
{
    fn drop(&mut self) {
        if !self.verified {
            let _ = self.filesystem.remove_file(&self.path);
        }
    }
}
