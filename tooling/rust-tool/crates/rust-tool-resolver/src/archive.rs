use std::{
    collections::BTreeMap,
    fs::File,
    io::{Error as IoError, Read, copy, sink},
    path::{Component as PathComponent, Path},
};

use flate2::read::GzDecoder;
use rust_tool_binstall::{BinaryLocator, PackageCandidate};
use rust_tool_model::{ArchiveFormat, ArchivePath, CommandId};
use tar::Archive;
use xz2::read::XzDecoder;
use zip::ZipArchive;

use crate::error::ResolverError;

struct SearchPathRequest<'a> {
    command: &'a CommandId,
    paths: &'a [ArchivePath],
    allow_single_directory: bool,
    entries: &'a [String],
    url: &'a str,
}

pub(crate) struct ArchiveInspector;

impl ArchiveInspector {
    pub(crate) fn resolve_search_paths(
        archive_path: &Path,
        candidate: &PackageCandidate,
        commands: &[CommandId],
    ) -> Result<BTreeMap<CommandId, ArchivePath>, ResolverError> {
        let url = candidate.url();
        let entries = Self::file_entries(archive_path, candidate.format(), url)?;
        let mut binaries = BTreeMap::new();
        let mut fallback_directory = None;

        for command in commands {
            let locator = candidate
                .binary_locators()
                .get(command.as_str())
                .ok_or_else(|| ResolverError::MissingBinary {
                    url: url.to_owned(),
                    command: command.to_string(),
                })?;
            let path = match locator {
                BinaryLocator::Exact(path) => {
                    if !entries.iter().any(|entry| entry == path.as_str()) {
                        return Err(ResolverError::MissingBinary {
                            url: url.to_owned(),
                            command: command.to_string(),
                        });
                    }
                    path.clone()
                }
                BinaryLocator::Search {
                    paths,
                    allow_single_directory,
                } => Self::select_search_path(
                    SearchPathRequest {
                        command,
                        paths,
                        allow_single_directory: *allow_single_directory,
                        entries: &entries,
                        url,
                    },
                    &mut fallback_directory,
                )?,
            };
            binaries.insert(command.clone(), path);
        }
        Self::validate_selected_entries(archive_path, candidate.format(), &binaries, url)?;
        Ok(binaries)
    }

    fn validate_selected_entries(
        archive_path: &Path,
        format: ArchiveFormat,
        binaries: &BTreeMap<CommandId, ArchivePath>,
        url: &str,
    ) -> Result<(), ResolverError> {
        if format != ArchiveFormat::Zip {
            return Ok(());
        }
        let file = File::open(archive_path)?;
        let mut archive =
            ZipArchive::new(file).map_err(|error| ResolverError::ArchiveInspection {
                url: url.to_owned(),
                reason: error.to_string(),
            })?;
        let selected = binaries
            .iter()
            .map(|(command, path)| (path.as_str(), command.to_string()))
            .collect::<BTreeMap<_, _>>();
        let mut found = BTreeMap::new();
        for index in 0..archive.len() {
            let mut entry =
                archive
                    .by_index(index)
                    .map_err(|error| ResolverError::ArchiveInspection {
                        url: url.to_owned(),
                        reason: error.to_string(),
                    })?;
            if entry.is_dir() {
                continue;
            }
            let Some(path) = normalize_path(entry.name()) else {
                continue;
            };
            let Some(command) = selected.get(path.as_str()) else {
                continue;
            };
            let bytes = copy(&mut entry, &mut sink()).map_err(|error| {
                ResolverError::ArchiveInspection {
                    url: url.to_owned(),
                    reason: format!("failed to read binary `{path}`: {error}"),
                }
            })?;
            if bytes == 0 {
                return Err(ResolverError::ArchiveInspection {
                    url: url.to_owned(),
                    reason: format!("selected binary `{path}` for command `{command}` is empty"),
                });
            }
            found.insert(command.as_str(), ());
        }
        for command in binaries.keys() {
            if !found.contains_key(command.as_str()) {
                return Err(ResolverError::MissingBinary {
                    url: url.to_owned(),
                    command: command.to_string(),
                });
            }
        }
        Ok(())
    }

    fn file_entries(
        archive_path: &Path,
        format: ArchiveFormat,
        url: &str,
    ) -> Result<Vec<String>, ResolverError> {
        let file = File::open(archive_path)?;
        let entries = match format {
            ArchiveFormat::TarGz => Self::tar_entries(GzDecoder::new(file), url)?,
            ArchiveFormat::TarXz | ArchiveFormat::Txz => {
                Self::tar_entries(XzDecoder::new(file), url)?
            }
            ArchiveFormat::Zip => Self::zip_entries(file, url)?,
            ArchiveFormat::Raw => Vec::new(),
        };
        Ok(entries)
    }

    fn tar_entries<Reader>(reader: Reader, url: &str) -> Result<Vec<String>, ResolverError>
    where
        Reader: Read,
    {
        let mut archive = Archive::new(reader);
        let mut files = Vec::new();
        let entries = archive
            .entries()
            .map_err(|error| Self::inspection_error(url, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| Self::inspection_error(url, error))?;
            if !entry.header().entry_type().is_file() {
                continue;
            }
            let path = entry
                .path()
                .map_err(|error| Self::inspection_error(url, error))?;
            if let Some(path) = path.to_str().and_then(normalize_path) {
                files.push(path);
            }
        }
        Ok(files)
    }

    fn zip_entries(file: File, url: &str) -> Result<Vec<String>, ResolverError> {
        let mut archive =
            ZipArchive::new(file).map_err(|error| ResolverError::ArchiveInspection {
                url: url.to_owned(),
                reason: error.to_string(),
            })?;
        let mut files = Vec::new();
        for index in 0..archive.len() {
            let entry =
                archive
                    .by_index(index)
                    .map_err(|error| ResolverError::ArchiveInspection {
                        url: url.to_owned(),
                        reason: error.to_string(),
                    })?;
            if entry.is_dir() {
                continue;
            }
            if let Some(path) = normalize_path(entry.name()) {
                files.push(path);
            }
        }
        Ok(files)
    }

    fn select_search_path(
        request: SearchPathRequest<'_>,
        fallback_directory: &mut Option<String>,
    ) -> Result<ArchivePath, ResolverError> {
        if let Some(path) = request
            .paths
            .iter()
            .find(|path| request.entries.iter().any(|entry| entry == path.as_str()))
        {
            return Ok(path.clone());
        }
        if request.allow_single_directory
            && let Some(filename) = request
                .paths
                .first()
                .and_then(|path| path.as_str().rsplit('/').next())
        {
            let matches = request
                .entries
                .iter()
                .filter(|entry| entry.rsplit('/').next() == Some(filename))
                .collect::<Vec<_>>();
            if matches.len() == 1 {
                let path = matches[0];
                let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
                if fallback_directory
                    .as_ref()
                    .is_some_and(|previous| previous != directory)
                {
                    return Err(ResolverError::ArchiveInspection {
                        url: request.url.to_owned(),
                        reason: "binaries are not contained in one archive directory".to_owned(),
                    });
                }
                fallback_directory.get_or_insert_with(|| directory.to_owned());
                return ArchivePath::new(path.clone()).map_err(ResolverError::from);
            }
        }
        Err(ResolverError::MissingBinary {
            url: request.url.to_owned(),
            command: request.command.to_string(),
        })
    }

    fn inspection_error(url: &str, error: IoError) -> ResolverError {
        ResolverError::ArchiveInspection {
            url: url.to_owned(),
            reason: error.to_string(),
        }
    }
}

fn normalize_path(path: &str) -> Option<String> {
    let mut components = Vec::new();
    for component in Path::new(path).components() {
        match component {
            PathComponent::Normal(value) => components.push(value.to_str()?.to_owned()),
            PathComponent::CurDir => {}
            PathComponent::ParentDir | PathComponent::RootDir | PathComponent::Prefix(_) => {
                return None;
            }
        }
    }
    if components.is_empty() {
        None
    } else {
        Some(components.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Cursor, Write},
        path::Path,
        slice::from_ref,
        str::FromStr,
    };

    use flate2::{Compression, write::GzEncoder};
    use rust_tool_binstall::{
        BinaryLocator, BinstallOverrideSet, BinstallResolutionContext, CrateManifest,
        GithubRelease, PackageCandidate,
    };
    use rust_tool_model::{ArchivePath, ArtifactTriple, CommandId, SemverVersion};
    use tar::{Builder, Header};
    use tempfile::NamedTempFile;
    use zip::{CompressionMethod, write::SimpleFileOptions, write::ZipWriter};

    use crate::error::ResolverError;

    use super::ArchiveInspector;

    #[test]
    fn archive_listing_selects_the_first_existing_binary_path() {
        let candidate = candidate();
        let command = CommandId::from_str("demo").expect("valid command ID");
        let locator = candidate
            .binary_locators()
            .get(command.as_str())
            .expect("binary locator exists");
        let paths = match locator {
            BinaryLocator::Search { paths, .. } => paths,
            BinaryLocator::Exact(_) => panic!("fixture uses search paths"),
        };
        let expected = paths.get(1).expect("second candidate path exists");
        let archive_bytes = archive_with_path(expected);
        let archive = temporary_archive(&archive_bytes);
        let selected =
            ArchiveInspector::resolve_search_paths(archive.path(), &candidate, from_ref(&command))
                .expect("archive contains a candidate binary path");

        assert_eq!(selected[&command], *expected);
    }

    #[test]
    fn single_directory_fallback_uses_the_archive_entry_path() {
        let candidate = candidate();
        let command = CommandId::from_str("demo").expect("valid command ID");
        let archive_bytes = archive_with_path(
            &ArchivePath::new("release-contents/demo".to_owned()).expect("safe archive path"),
        );
        let archive = temporary_archive(&archive_bytes);
        let selected =
            ArchiveInspector::resolve_search_paths(archive.path(), &candidate, from_ref(&command))
                .expect("single directory fallback finds the binary");

        assert_eq!(selected[&command].as_str(), "release-contents/demo");
    }

    #[test]
    fn corrupted_selected_zip_entry_is_rejected() {
        let candidate = zip_candidate();
        let command = CommandId::from_str("demo").expect("valid command ID");
        let mut bytes = zip_archive(b"binary");
        let content_offset = bytes
            .windows(b"binary".len())
            .position(|window| window == b"binary")
            .expect("stored ZIP entry contains its original bytes");
        bytes[content_offset] = b'B';
        let archive = temporary_archive(&bytes);

        let error =
            ArchiveInspector::resolve_search_paths(archive.path(), &candidate, from_ref(&command))
                .expect_err("a checksum-invalid ZIP entry must not resolve");

        assert!(matches!(error, ResolverError::ArchiveInspection { .. }));
    }

    #[test]
    fn empty_selected_zip_entry_is_rejected() {
        let candidate = zip_candidate();
        let command = CommandId::from_str("demo").expect("valid command ID");
        let archive = temporary_archive(&zip_archive(b""));

        let error =
            ArchiveInspector::resolve_search_paths(archive.path(), &candidate, from_ref(&command))
                .expect_err("an empty ZIP entry must not resolve as a binary");

        assert!(matches!(error, ResolverError::ArchiveInspection { .. }));
    }

    fn candidate() -> PackageCandidate {
        let manifest = CrateManifest::from_toml(
            "[package]\nname = \"demo\"\nversion = \"1.2.3\"\nrepository = \"https://github.com/example/demo\"\n\n[[bin]]\nname = \"demo\"\n",
        )
        .expect("fixture package manifest parses");
        let target =
            ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid artifact target");
        GithubRelease::candidates_for(&manifest, &target, &["demo".to_owned()])
            .expect("candidate metadata resolves")
            .into_iter()
            .next()
            .expect("candidate exists")
    }

    fn zip_candidate() -> PackageCandidate {
        let manifest = CrateManifest::from_toml(
            "[package]\nname = \"demo\"\nversion = \"1.2.3\"\n\n[package.metadata.binstall]\npkg-url = \"https://example.com/demo.zip\"\npkg-fmt = \"zip\"\nbin-dir = \"{bin}\"\n\n[[bin]]\nname = \"demo\"\n",
        )
        .expect("fixture package manifest parses");
        let target =
            ArtifactTriple::from_str("x86_64-unknown-linux-gnu").expect("valid artifact target");
        let context = BinstallResolutionContext::new(
            SemverVersion::from_str("1.30.0").expect("metadata version parses"),
            BinstallOverrideSet::default(),
        );
        manifest
            .metadata_candidates_for(&target, &["demo".to_owned()], &context)
            .expect("ZIP candidate metadata resolves")
            .into_iter()
            .next()
            .expect("ZIP candidate exists")
    }

    fn zip_archive(contents: &[u8]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                "demo",
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
            )
            .expect("start ZIP binary fixture");
        writer
            .write_all(contents)
            .expect("write ZIP binary fixture");
        writer.finish().expect("finish ZIP fixture").into_inner()
    }

    fn archive_with_path(path: &ArchivePath) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut archive = Builder::new(&mut encoder);
            let mut header = Header::new_gnu();
            header.set_size(6);
            header.set_mode(0o755);
            header.set_cksum();
            archive
                .append_data(&mut header, Path::new(path.as_str()), &b"binary"[..])
                .expect("append fixture binary");
            archive.finish().expect("finish fixture archive");
        }
        encoder.finish().expect("finish fixture compression")
    }

    fn temporary_archive(bytes: &[u8]) -> NamedTempFile {
        let mut file = NamedTempFile::new().expect("create archive fixture file");
        file.write_all(bytes).expect("write archive fixture");
        file
    }
}
