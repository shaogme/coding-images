use std::{
    collections::BTreeMap,
    env,
    io::{Error as IoError, ErrorKind},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use hex::encode;
use rust_tool_binstall::PackageCandidate;
use rust_tool_model::{ArchiveFormat, ArchivePath, CommandId, Sha256Digest};
use rust_tool_net::{HttpClient, HttpHeaders};
use serde::Deserialize;
use serde_json::from_slice;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::{
    fs::File as AsyncFile,
    io::{AsyncWrite, AsyncWriteExt},
    task::spawn_blocking,
};

use crate::{archive::ArchiveInspector, error::ResolverError};

const MAX_METADATA_BYTES: usize = 32 * 1024 * 1024;
const MAX_CRATE_ARCHIVE_BYTES: usize = 256 * 1024 * 1024;
const MAX_PROVIDER_PAGES: usize = 100;
const GITHUB_API_HEADERS: [(&str, &str); 2] = [
    ("accept", "application/vnd.github+json"),
    ("x-github-api-version", "2022-11-28"),
];

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct CrateVersionRecord {
    pub(crate) num: String,
    pub(crate) yanked: bool,
    pub(crate) checksum: String,
}

#[derive(Deserialize)]
struct CrateVersionsResponse {
    versions: Vec<CrateVersionRecord>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GithubReleaseAsset {
    pub(crate) browser_download_url: String,
    pub(crate) digest: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GithubReleaseRecord {
    pub(crate) tag_name: String,
    pub(crate) prerelease: bool,
    pub(crate) draft: bool,
    #[serde(default)]
    pub(crate) assets: Vec<GithubReleaseAsset>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GithubTagRecord {
    pub(crate) name: String,
}

#[derive(Clone)]
pub(crate) struct HttpSource {
    client: Arc<HttpClient>,
}

struct BoundedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

struct HashingSink {
    digest: Sha256,
    bytes_written: usize,
}

struct FileHashingSink {
    file: AsyncFile,
    digest: Sha256,
}

pub(crate) struct DownloadedArtifact {
    pub(crate) checksum: Sha256Digest,
    pub(crate) binaries: Option<BTreeMap<CommandId, ArchivePath>>,
}

impl HttpSource {
    pub(crate) fn new(client: Arc<HttpClient>) -> Self {
        Self { client }
    }

    pub(crate) async fn crate_versions(
        &self,
        crate_name: &str,
    ) -> Result<Vec<CrateVersionRecord>, ResolverError> {
        let url = format!("https://crates.io/api/v1/crates/{crate_name}/versions");
        let source = self.fetch_bytes(&url, MAX_METADATA_BYTES, None).await?;
        let response = from_slice::<CrateVersionsResponse>(&source)?;
        Ok(response.versions)
    }

    pub(crate) async fn crate_archive(
        &self,
        crate_name: &str,
        version: &str,
    ) -> Result<Vec<u8>, ResolverError> {
        let url =
            format!("https://static.crates.io/crates/{crate_name}/{crate_name}-{version}.crate");
        self.fetch_bytes(&url, MAX_CRATE_ARCHIVE_BYTES, None).await
    }

    pub(crate) async fn github_releases(
        &self,
        repository: &str,
    ) -> Result<Vec<GithubReleaseRecord>, ResolverError> {
        let mut releases = Vec::new();
        let headers = Self::github_api_headers(Self::github_token());
        for page in 1..=MAX_PROVIDER_PAGES {
            let url = format!(
                "https://api.github.com/repos/{repository}/releases?per_page=100&page={page}"
            );
            let bytes = self
                .fetch_bytes(&url, MAX_METADATA_BYTES, Some(&headers))
                .await?;
            let mut current = from_slice::<Vec<GithubReleaseRecord>>(&bytes)?;
            let page_is_last = current.len() < 100;
            releases.append(&mut current);
            if page_is_last {
                break;
            }
            if page == MAX_PROVIDER_PAGES {
                return Err(ResolverError::PaginationLimit {
                    provider: "GitHub".to_owned(),
                    package: repository.to_owned(),
                });
            }
        }
        Ok(releases)
    }

    pub(crate) async fn github_tags(
        &self,
        repository: &str,
    ) -> Result<Vec<GithubTagRecord>, ResolverError> {
        let mut tags = Vec::new();
        let headers = Self::github_api_headers(Self::github_token());
        for page in 1..=MAX_PROVIDER_PAGES {
            let url =
                format!("https://api.github.com/repos/{repository}/tags?per_page=100&page={page}");
            let bytes = self
                .fetch_bytes(&url, MAX_METADATA_BYTES, Some(&headers))
                .await?;
            let mut current = from_slice::<Vec<GithubTagRecord>>(&bytes)?;
            let page_is_last = current.len() < 100;
            tags.append(&mut current);
            if page_is_last {
                break;
            }
            if page == MAX_PROVIDER_PAGES {
                return Err(ResolverError::PaginationLimit {
                    provider: "GitHub tags".to_owned(),
                    package: repository.to_owned(),
                });
            }
        }
        Ok(tags)
    }

    pub(crate) async fn rust_dist_manifest(&self, url: &str) -> Result<Vec<u8>, ResolverError> {
        self.fetch_bytes(url, MAX_METADATA_BYTES, None).await
    }

    pub(crate) async fn rustup_checksum(
        &self,
        version: &str,
        target: &str,
    ) -> Result<Vec<u8>, ResolverError> {
        let url = format!(
            "https://static.rust-lang.org/rustup/archive/{version}/{target}/rustup-init.sha256"
        );
        self.fetch_bytes(&url, 4096, None).await
    }

    pub(crate) async fn download_digest(&self, url: &str) -> Result<Sha256Digest, ResolverError> {
        let mut sink = HashingSink::new();
        self.client.download_to(url, &mut sink).await?;
        sink.finish()
    }

    pub(crate) async fn download_raw_digest(
        &self,
        url: &str,
    ) -> Result<Sha256Digest, ResolverError> {
        let mut sink = HashingSink::new();
        self.client
            .download_to_with_headers(url, &Self::artifact_download_headers(), &mut sink)
            .await?;
        sink.finish_nonempty(url)
    }

    pub(crate) async fn download_candidate(
        &self,
        candidate: &PackageCandidate,
        commands: &[CommandId],
    ) -> Result<DownloadedArtifact, ResolverError> {
        if candidate.format() == ArchiveFormat::Raw {
            return Ok(DownloadedArtifact {
                checksum: self.download_raw_digest(candidate.url()).await?,
                binaries: None,
            });
        }

        let temporary = NamedTempFile::new()?;
        let path = temporary.path().to_path_buf();
        let file = AsyncFile::create(&path).await?;
        let mut sink = FileHashingSink::new(file);
        self.client
            .download_to_with_headers(
                candidate.url(),
                &Self::artifact_download_headers(),
                &mut sink,
            )
            .await?;
        sink.flush().await?;
        let checksum = sink.finish();
        let inspection_path = path.clone();
        let inspection_candidate = candidate.clone();
        let inspection_commands = commands.to_vec();
        let binaries = spawn_blocking(move || {
            ArchiveInspector::resolve_search_paths(
                &inspection_path,
                &inspection_candidate,
                &inspection_commands,
            )
        })
        .await
        .map_err(|error| ResolverError::BackgroundInspection {
            reason: error.to_string(),
        })??;
        Ok(DownloadedArtifact {
            checksum,
            binaries: Some(binaries),
        })
    }

    async fn fetch_bytes(
        &self,
        url: &str,
        limit: usize,
        headers: Option<&HttpHeaders>,
    ) -> Result<Vec<u8>, ResolverError> {
        let mut destination = BoundedBuffer::new(limit);
        let empty_headers = HttpHeaders::new();
        self.client
            .download_to_with_headers(url, headers.unwrap_or(&empty_headers), &mut destination)
            .await?;
        Ok(destination.into_bytes())
    }

    fn headers_from_pairs(values: &[(&str, &str)]) -> HttpHeaders {
        values
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn github_api_headers(token: Option<String>) -> HttpHeaders {
        let mut headers = Self::headers_from_pairs(&GITHUB_API_HEADERS);
        if let Some(token) = token {
            headers.insert("authorization".to_owned(), format!("Bearer {token}"));
        }
        headers
    }

    fn artifact_download_headers() -> HttpHeaders {
        Self::headers_from_pairs(&[("cache-control", "no-cache")])
    }

    fn github_token() -> Option<String> {
        Self::select_github_token(env::var("GITHUB_TOKEN").ok(), env::var("GH_TOKEN").ok())
    }

    fn select_github_token(
        github_token: Option<String>,
        gh_token: Option<String>,
    ) -> Option<String> {
        [github_token, gh_token]
            .into_iter()
            .flatten()
            .find(|token| !token.trim().is_empty())
    }
}

impl BoundedBuffer {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

impl AsyncWrite for BoundedBuffer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<Result<usize, IoError>> {
        if self.bytes.len().saturating_add(bytes.len()) > self.limit {
            return Poll::Ready(Err(IoError::new(
                ErrorKind::FileTooLarge,
                "response exceeds the configured byte limit",
            )));
        }
        self.bytes.extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Result<(), IoError>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
    ) -> Poll<Result<(), IoError>> {
        Poll::Ready(Ok(()))
    }
}

impl HashingSink {
    fn new() -> Self {
        Self {
            digest: Sha256::new(),
            bytes_written: 0,
        }
    }

    fn finish(self) -> Result<Sha256Digest, ResolverError> {
        let value = encode(self.digest.finalize());
        Sha256Digest::new(value).map_err(|_| ResolverError::InvalidDigest {
            package: "downloaded artifact".to_owned(),
            digest: "computed digest failed validation".to_owned(),
        })
    }

    fn finish_nonempty(self, url: &str) -> Result<Sha256Digest, ResolverError> {
        if self.bytes_written == 0 {
            return Err(ResolverError::EmptyArtifact {
                url: url.to_owned(),
            });
        }
        self.finish()
    }
}

impl FileHashingSink {
    fn new(file: AsyncFile) -> Self {
        Self {
            file,
            digest: Sha256::new(),
        }
    }

    fn finish(self) -> Sha256Digest {
        let value = encode(self.digest.finalize());
        Sha256Digest::new(value).expect("SHA-256 output is always a valid digest")
    }
}

impl AsyncWrite for HashingSink {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<Result<usize, IoError>> {
        self.digest.update(bytes);
        self.bytes_written = self.bytes_written.saturating_add(bytes.len());
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Result<(), IoError>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
    ) -> Poll<Result<(), IoError>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for FileHashingSink {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<Result<usize, IoError>> {
        let this = self.as_mut().get_mut();
        match Pin::new(&mut this.file).poll_write(context, bytes) {
            Poll::Ready(Ok(written)) => {
                this.digest.update(&bytes[..written]);
                Poll::Ready(Ok(written))
            }
            other => other,
        }
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Result<(), IoError>> {
        Pin::new(&mut self.as_mut().get_mut().file).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Result<(), IoError>> {
        Pin::new(&mut self.as_mut().get_mut().file).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use super::HttpSource;

    #[test]
    fn github_api_uses_an_optional_token_and_prefers_github_token() {
        assert_eq!(
            HttpSource::select_github_token(
                Some("primary".to_owned()),
                Some("fallback".to_owned())
            ),
            Some("primary".to_owned())
        );
        assert_eq!(
            HttpSource::select_github_token(Some(" ".to_owned()), Some("fallback".to_owned())),
            Some("fallback".to_owned())
        );
        assert_eq!(HttpSource::select_github_token(None, None), None);

        let headers = HttpSource::github_api_headers(Some("secret".to_owned()));
        assert_eq!(
            headers.get("authorization"),
            Some(&"Bearer secret".to_owned())
        );
        assert!(!HttpSource::github_api_headers(None).contains_key("authorization"));
    }
}
