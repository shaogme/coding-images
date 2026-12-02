use std::{
    collections::BTreeMap,
    fmt::Display,
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use flate2::read::GzDecoder;
use rust_tool_model::{ArchiveFormat, ArchivePath, CommandId};
use tar::Archive;
use tokio::task::spawn_blocking;
use xz2::read::XzDecoder;
use zip::{CompressionMethod, ZipArchive};

use crate::{InstallFileSystem, InstallerError};

const MAX_ENTRIES: usize = 250_000;
const MAX_FILE_SIZE: u64 = 1_073_741_824;
const MAX_EXPANDED_SIZE: u64 = 8_589_934_592;
const COPY_BUFFER_SIZE: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct ArchiveRequest {
    archive: PathBuf,
    destination: PathBuf,
    format: ArchiveFormat,
    binaries: BTreeMap<CommandId, ArchivePath>,
}

impl ArchiveRequest {
    pub(crate) fn binaries(
        archive: impl Into<PathBuf>,
        destination: impl Into<PathBuf>,
        format: ArchiveFormat,
        binaries: BTreeMap<CommandId, ArchivePath>,
    ) -> Self {
        Self {
            archive: archive.into(),
            destination: destination.into(),
            format,
            binaries,
        }
    }
}

pub(crate) struct ArchiveExtractor;

pub(crate) struct ExtractedArchive {
    pub(crate) binaries: BTreeMap<CommandId, PathBuf>,
}

impl ArchiveExtractor {
    pub(crate) async fn extract_blocking<F>(
        filesystem: Arc<F>,
        request: ArchiveRequest,
        archive_url: String,
    ) -> Result<ExtractedArchive, InstallerError>
    where
        F: InstallFileSystem,
    {
        spawn_blocking(move || Self::extract(filesystem.as_ref(), &request, &archive_url))
            .await
            .map_err(|error| InstallerError::BlockingTask {
                message: error.to_string(),
            })?
    }

    pub(crate) fn extract<F>(
        filesystem: &F,
        request: &ArchiveRequest,
        archive_url: &str,
    ) -> Result<ExtractedArchive, InstallerError>
    where
        F: InstallFileSystem,
    {
        filesystem.create_directory(&request.destination)?;
        match request.format {
            ArchiveFormat::Raw => Self::extract_raw(filesystem, request, archive_url),
            ArchiveFormat::TarGz => {
                let reader = filesystem.open_file(&request.archive)?;
                Self::extract_tar(filesystem, request, archive_url, GzDecoder::new(reader))
            }
            ArchiveFormat::TarXz | ArchiveFormat::Txz => {
                let reader = filesystem.open_file(&request.archive)?;
                Self::extract_tar(filesystem, request, archive_url, XzDecoder::new(reader))
            }
            ArchiveFormat::Zip => {
                let reader = filesystem.open_file(&request.archive)?;
                Self::extract_zip(filesystem, request, archive_url, reader)
            }
        }
    }

    fn extract_raw<F>(
        filesystem: &F,
        request: &ArchiveRequest,
        archive_url: &str,
    ) -> Result<ExtractedArchive, InstallerError>
    where
        F: InstallFileSystem,
    {
        let binaries = &request.binaries;
        if binaries.len() != 1 {
            return Err(InstallerError::UnsafeArchiveEntry {
                path: archive_url.to_owned(),
                reason: "raw artifacts must declare exactly one command".to_owned(),
            });
        }
        let (command, binary) = binaries.iter().next().expect("one binary was checked");
        let destination = request.destination.join(binary.as_str());
        Self::create_parent(filesystem, &destination)?;
        let mut input = filesystem.open_file(&request.archive)?;
        let mut output = filesystem.create_file(&destination)?;
        let copied = Self::copy_limited(&mut input, &mut output, archive_url)?;
        if copied == 0 {
            return Err(InstallerError::EmptyArtifact {
                url: archive_url.to_owned(),
            });
        }
        output
            .flush()
            .map_err(|error| InstallerError::io(&destination, error))?;
        filesystem.sync_file(&mut output, &destination)?;
        filesystem.set_executable(&destination)?;
        Ok(ExtractedArchive {
            binaries: BTreeMap::from([(command.clone(), destination)]),
        })
    }

    fn extract_tar<F, Reader>(
        filesystem: &F,
        request: &ArchiveRequest,
        archive_url: &str,
        reader: Reader,
    ) -> Result<ExtractedArchive, InstallerError>
    where
        F: InstallFileSystem,
        Reader: Read,
    {
        let mut archive = Archive::new(reader);
        let mut index = ArchiveIndex::new(archive_url);
        let mut extracted = BTreeMap::new();
        let entries = archive
            .entries()
            .map_err(|error| Self::archive_error(archive_url, error))?;
        for entry in entries {
            let mut entry = entry.map_err(|error| Self::archive_error(archive_url, error))?;
            let source_path = entry
                .path()
                .map_err(|error| Self::archive_error(archive_url, error))?
                .into_owned();
            let relative = Self::safe_path(&source_path, archive_url)?;
            if relative.as_os_str().is_empty() {
                if !entry.header().entry_type().is_dir() {
                    return Err(Self::unsafe_entry(
                        archive_url,
                        ".",
                        "the archive root must be a directory",
                    ));
                }
                continue;
            }
            let entry_type = entry.header().entry_type();
            if !entry_type.is_file() && !entry_type.is_dir() {
                return Err(Self::unsafe_entry(
                    archive_url,
                    &relative.display().to_string(),
                    "links, devices, and special entries are not supported",
                ));
            }
            let size = entry
                .header()
                .size()
                .map_err(|error| Self::archive_error(archive_url, error))?;
            index.register(&relative, entry_type.is_dir(), size)?;
            let selected = Self::selected_binaries(request, &relative);
            if entry_type.is_dir() {
                continue;
            }
            if !selected.is_empty() {
                let destination = request.destination.join(&relative);
                Self::create_parent(filesystem, &destination)?;
                let mut output = filesystem.create_file(&destination)?;
                let copied = Self::copy_limited(&mut entry, &mut output, archive_url)?;
                if copied != size {
                    return Err(Self::unsafe_entry(
                        archive_url,
                        &relative.display().to_string(),
                        "file length differs from its archive header",
                    ));
                }
                output
                    .flush()
                    .map_err(|error| InstallerError::io(&destination, error))?;
                filesystem.sync_file(&mut output, &destination)?;
                filesystem.set_executable(&destination)?;
                for command in selected {
                    extracted.insert(command.clone(), destination.clone());
                }
            }
        }
        Self::finish_extraction(request, archive_url, extracted)
    }

    fn extract_zip<F, Reader>(
        filesystem: &F,
        request: &ArchiveRequest,
        archive_url: &str,
        reader: Reader,
    ) -> Result<ExtractedArchive, InstallerError>
    where
        F: InstallFileSystem,
        Reader: Read + Seek,
    {
        let mut archive =
            ZipArchive::new(reader).map_err(|error| Self::archive_error(archive_url, error))?;
        let mut index = ArchiveIndex::new(archive_url);
        let mut extracted = BTreeMap::new();
        for index_number in 0..archive.len() {
            let mut entry = archive
                .by_index(index_number)
                .map_err(|error| Self::archive_error(archive_url, error))?;
            let raw_name = entry.name().to_owned();
            let relative = Self::safe_path(Path::new(&raw_name), archive_url)?;
            if relative.as_os_str().is_empty() {
                continue;
            }
            match entry.compression() {
                CompressionMethod::Stored | CompressionMethod::Deflated => {}
                method => {
                    return Err(InstallerError::UnsupportedCompression {
                        archive: archive_url.to_owned(),
                        method: format!("{method:?}"),
                    });
                }
            }
            let unix_mode = entry.unix_mode().unwrap_or_default();
            let file_type = unix_mode & 0o170000;
            let is_directory = entry.is_dir() || raw_name.ends_with('/');
            if file_type == 0o120000
                || (file_type != 0 && file_type != 0o100000 && file_type != 0o040000)
            {
                return Err(Self::unsafe_entry(
                    archive_url,
                    &raw_name,
                    "links, devices, and special entries are not supported",
                ));
            }
            let is_file = entry.is_file() && !is_directory;
            if !is_file && !is_directory {
                return Err(Self::unsafe_entry(
                    archive_url,
                    &raw_name,
                    "entry is not a file or directory",
                ));
            }
            let size = entry.size();
            index.register(&relative, is_directory, size)?;
            let selected = Self::selected_binaries(request, &relative);
            if is_directory {
                continue;
            }
            if !selected.is_empty() {
                let destination = request.destination.join(&relative);
                Self::create_parent(filesystem, &destination)?;
                let mut output = filesystem.create_file(&destination)?;
                let copied = Self::copy_limited(&mut entry, &mut output, archive_url)?;
                if copied != size {
                    return Err(Self::unsafe_entry(
                        archive_url,
                        &raw_name,
                        "file length differs from its archive header",
                    ));
                }
                output
                    .flush()
                    .map_err(|error| InstallerError::io(&destination, error))?;
                filesystem.sync_file(&mut output, &destination)?;
                filesystem.set_executable(&destination)?;
                for command in selected {
                    extracted.insert(command.clone(), destination.clone());
                }
            }
        }
        Self::finish_extraction(request, archive_url, extracted)
    }

    fn selected_binaries<'a>(request: &'a ArchiveRequest, path: &Path) -> Vec<&'a CommandId> {
        request
            .binaries
            .iter()
            .filter_map(|(command, binary)| (Path::new(binary.as_str()) == path).then_some(command))
            .collect()
    }

    fn finish_extraction(
        request: &ArchiveRequest,
        archive_url: &str,
        extracted: BTreeMap<CommandId, PathBuf>,
    ) -> Result<ExtractedArchive, InstallerError> {
        for (command, path) in &request.binaries {
            if !extracted.contains_key(command) {
                return Err(InstallerError::MissingBinary {
                    archive: archive_url.to_owned(),
                    command: command.to_string(),
                    path: path.to_string(),
                });
            }
        }
        Ok(ExtractedArchive {
            binaries: extracted,
        })
    }

    fn create_parent<F>(filesystem: &F, path: &Path) -> Result<(), InstallerError>
    where
        F: InstallFileSystem,
    {
        if let Some(parent) = path.parent() {
            filesystem.create_directory(parent)?;
        }
        Ok(())
    }

    fn safe_path(path: &Path, archive_url: &str) -> Result<PathBuf, InstallerError> {
        let raw = path.to_str().ok_or_else(|| {
            Self::unsafe_entry(
                archive_url,
                &path.display().to_string(),
                "entry path is not UTF-8",
            )
        })?;
        if raw.contains('\\')
            || raw.contains(':')
            || raw.chars().any(char::is_control)
            || raw.starts_with('/')
        {
            return Err(Self::unsafe_entry(
                archive_url,
                raw,
                "entry path is absolute or contains a forbidden character",
            ));
        }
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Normal(value) => normalized.push(value),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(Self::unsafe_entry(
                        archive_url,
                        raw,
                        "entry path escapes its extraction root",
                    ));
                }
            }
        }
        Ok(normalized)
    }

    fn copy_limited<Reader, Writer>(
        reader: &mut Reader,
        writer: &mut Writer,
        archive_url: &str,
    ) -> Result<u64, InstallerError>
    where
        Reader: Read,
        Writer: io::Write,
    {
        let mut buffer = [0_u8; COPY_BUFFER_SIZE];
        let mut total = 0_u64;
        loop {
            let count = reader
                .read(&mut buffer)
                .map_err(|error| Self::archive_error(archive_url, error))?;
            if count == 0 {
                return Ok(total);
            }
            total = total
                .checked_add(count as u64)
                .filter(|size| *size <= MAX_FILE_SIZE)
                .ok_or_else(|| {
                    Self::unsafe_entry(archive_url, "<file>", "file exceeds the size limit")
                })?;
            writer
                .write_all(&buffer[..count])
                .map_err(|error| InstallerError::io(archive_url, error))?;
        }
    }

    fn archive_error(archive_url: &str, error: impl Display) -> InstallerError {
        Self::unsafe_entry(archive_url, "<archive>", &error.to_string())
    }

    fn unsafe_entry(archive_url: &str, path: &str, reason: &str) -> InstallerError {
        InstallerError::UnsafeArchiveEntry {
            path: format!("{archive_url}: {path}"),
            reason: reason.to_owned(),
        }
    }
}

struct ArchiveIndex<'a> {
    archive_url: &'a str,
    paths: BTreeMap<PathBuf, bool>,
    entries: usize,
    expanded_size: u64,
}

impl<'a> ArchiveIndex<'a> {
    fn new(archive_url: &'a str) -> Self {
        Self {
            archive_url,
            paths: BTreeMap::new(),
            entries: 0,
            expanded_size: 0,
        }
    }

    fn register(
        &mut self,
        path: &Path,
        is_directory: bool,
        size: u64,
    ) -> Result<(), InstallerError> {
        self.entries += 1;
        if self.entries > MAX_ENTRIES {
            return Err(ArchiveExtractor::unsafe_entry(
                self.archive_url,
                &path.display().to_string(),
                "archive contains too many entries",
            ));
        }
        self.expanded_size = self
            .expanded_size
            .checked_add(size)
            .filter(|total| *total <= MAX_EXPANDED_SIZE)
            .ok_or_else(|| {
                ArchiveExtractor::unsafe_entry(
                    self.archive_url,
                    &path.display().to_string(),
                    "archive exceeds the expanded-size limit",
                )
            })?;
        if size > MAX_FILE_SIZE {
            return Err(ArchiveExtractor::unsafe_entry(
                self.archive_url,
                &path.display().to_string(),
                "entry exceeds the file-size limit",
            ));
        }
        if self.paths.contains_key(path) {
            return Err(ArchiveExtractor::unsafe_entry(
                self.archive_url,
                &path.display().to_string(),
                "archive repeats a path",
            ));
        }
        if path.ancestors().skip(1).any(|ancestor| {
            self.paths
                .get(ancestor)
                .is_some_and(|ancestor_is_directory| !ancestor_is_directory)
        }) {
            return Err(ArchiveExtractor::unsafe_entry(
                self.archive_url,
                &path.display().to_string(),
                "a parent entry is not a directory",
            ));
        }
        if !is_directory && self.paths.keys().any(|existing| existing.starts_with(path)) {
            return Err(ArchiveExtractor::unsafe_entry(
                self.archive_url,
                &path.display().to_string(),
                "a file entry conflicts with an existing child path",
            ));
        }
        self.paths.insert(path.to_path_buf(), is_directory);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        fs,
        io::{Cursor, Write},
    };

    use flate2::{Compression, write::GzEncoder};
    use rust_tool_model::{ArchiveFormat, ArchivePath, CommandId};
    use tar::{Builder, EntryType, Header};
    use tempfile::tempdir;
    use xz2::write::XzEncoder;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    use super::{ArchiveExtractor, ArchiveRequest};
    use crate::{InstallFileSystem, InstallerError, OsInstallFileSystem};

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[derive(Clone, Copy)]
    struct ArchiveFile<'a> {
        path: &'a str,
        content: &'a [u8],
        mode: u32,
    }

    fn command() -> CommandId {
        "demo".parse().expect("command parses")
    }

    fn binary() -> ArchivePath {
        ArchivePath::new("bin/demo").expect("archive path is safe")
    }

    fn tar_gz(files: &[ArchiveFile<'_>]) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut archive = Builder::new(encoder);
        for file in files {
            let mut header = Header::new_gnu();
            header.set_size(file.content.len() as u64);
            header.set_mode(file.mode);
            header.set_cksum();
            archive
                .append_data(&mut header, file.path, Cursor::new(file.content))
                .expect("file appends");
        }
        archive
            .into_inner()
            .expect("tar closes")
            .finish()
            .expect("gzip closes")
    }

    fn tar_xz(files: &[ArchiveFile<'_>]) -> Vec<u8> {
        let encoder = XzEncoder::new(Vec::new(), 6);
        let mut archive = Builder::new(encoder);
        for file in files {
            let mut header = Header::new_gnu();
            header.set_size(file.content.len() as u64);
            header.set_mode(file.mode);
            header.set_cksum();
            archive
                .append_data(&mut header, file.path, Cursor::new(file.content))
                .expect("file appends");
        }
        archive
            .into_inner()
            .expect("tar closes")
            .finish()
            .expect("xz closes")
    }

    fn traversal_tar_gz() -> Vec<u8> {
        let mut archive = Builder::new(Vec::new());
        let mut header = Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(&mut header, "escape", Cursor::new(b"wrong"))
            .expect("safe path appends before mutation");
        let mut bytes = archive.into_inner().expect("tar closes");
        bytes[..100].fill(0);
        bytes[..9].copy_from_slice(b"../escape");
        bytes[148..156].fill(b' ');
        let checksum = bytes[..512].iter().map(|byte| *byte as u64).sum::<u64>();
        let checksum_field = format!("{checksum:06o}\0 ");
        bytes[148..156].copy_from_slice(checksum_field.as_bytes());
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&bytes).expect("tar gzip writes");
        encoder.finish().expect("gzip closes")
    }

    fn zip(files: &[ArchiveFile<'_>]) -> Vec<u8> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o755);
        for file in files {
            archive
                .start_file(file.path, options)
                .expect("zip entry starts");
            archive.write_all(file.content).expect("zip entry writes");
        }
        archive.finish().expect("zip closes").into_inner()
    }

    fn extract(format: ArchiveFormat, archive_bytes: &[u8]) -> Result<(), InstallerError> {
        let temp = tempdir().expect("temporary directory is available");
        let archive_path = temp.path().join("artifact.bin");
        fs::write(&archive_path, archive_bytes).expect("archive writes");
        let destination = temp.path().join("installed");
        let binaries = BTreeMap::from([(command(), binary())]);
        let request = ArchiveRequest::binaries(&archive_path, &destination, format, binaries);
        ArchiveExtractor::extract(
            &OsInstallFileSystem,
            &request,
            "https://example.invalid/pkg",
        )?;
        Ok(())
    }

    fn link_archive(path: &str, target: &str, kind: EntryType) -> Vec<u8> {
        let encoder = GzEncoder::new(Vec::new(), Compression::default());
        let mut archive = Builder::new(encoder);
        let mut header = Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(0);
        header.set_mode(0o777);
        header.set_link_name(target).expect("link target is stored");
        header.set_cksum();
        archive
            .append_data(&mut header, path, Cursor::new([]))
            .expect("link entry appends");
        archive
            .into_inner()
            .expect("tar closes")
            .finish()
            .expect("gzip closes")
    }

    #[test]
    fn installs_gzip_xz_txz_zip_and_raw_binary_contents() {
        let file = ArchiveFile {
            path: "bin/demo",
            content: b"fixture executable",
            mode: 0o755,
        };
        extract(ArchiveFormat::TarGz, &tar_gz(&[file])).expect("gzip archive installs");
        extract(ArchiveFormat::TarXz, &tar_xz(&[file])).expect("xz archive installs");
        extract(ArchiveFormat::Txz, &tar_xz(&[file])).expect("txz archive installs");
        extract(ArchiveFormat::Zip, &zip(&[file])).expect("zip archive installs");

        let temp = tempdir().expect("temporary directory is available");
        let archive_path = temp.path().join("raw.bin");
        fs::write(&archive_path, b"raw executable").expect("raw artifact writes");
        let command = "rustup".parse().expect("command parses");
        let binary = ArchivePath::new("rustup-init").expect("archive path is safe");
        let request = ArchiveRequest::binaries(
            &archive_path,
            temp.path().join("raw-install"),
            ArchiveFormat::Raw,
            BTreeMap::from([(command, binary)]),
        );
        let extracted = ArchiveExtractor::extract(
            &OsInstallFileSystem,
            &request,
            "https://example.invalid/rustup-init",
        )
        .expect("raw binary installs");
        let path = extracted
            .binaries
            .values()
            .next()
            .expect("raw command has a file");
        assert_eq!(fs::read(path).expect("raw file reads"), b"raw executable");
    }

    #[test]
    fn rejects_archive_path_traversal_duplicate_paths_and_escaping_links() {
        let valid = ArchiveFile {
            path: "bin/demo",
            content: b"valid",
            mode: 0o755,
        };
        assert!(extract(ArchiveFormat::TarGz, &traversal_tar_gz()).is_err());
        assert!(extract(ArchiveFormat::TarGz, &tar_gz(&[valid, valid])).is_err());
        assert!(
            extract(
                ArchiveFormat::TarGz,
                &link_archive("bin/demo", "../../outside", EntryType::Symlink)
            )
            .is_err()
        );
        assert!(
            extract(
                ArchiveFormat::TarGz,
                &link_archive("bin/demo", "../../outside", EntryType::Link)
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_missing_binaries_and_does_not_preserve_setuid_bits() {
        let other = ArchiveFile {
            path: "bin/other",
            content: b"other",
            mode: 0o755,
        };
        assert!(extract(ArchiveFormat::TarGz, &tar_gz(&[other])).is_err());

        let temp = tempdir().expect("temporary directory is available");
        let archive_path = temp.path().join("setuid.tar.gz");
        let setuid = ArchiveFile {
            path: "bin/demo",
            content: b"executable",
            mode: 0o4755,
        };
        fs::write(&archive_path, tar_gz(&[setuid])).expect("archive writes");
        let destination = temp.path().join("setuid-install");
        let request = ArchiveRequest::binaries(
            &archive_path,
            &destination,
            ArchiveFormat::TarGz,
            BTreeMap::from([(command(), binary())]),
        );
        ArchiveExtractor::extract(
            &OsInstallFileSystem,
            &request,
            "https://example.invalid/setuid.tar.gz",
        )
        .expect("declared executable installs");
        let installed = destination.join("bin/demo");
        assert!(
            OsInstallFileSystem
                .is_executable(&installed)
                .expect("file metadata reads")
        );
        #[cfg(unix)]
        {
            let mode = fs::metadata(installed)
                .expect("installed binary exists")
                .permissions()
                .mode();
            assert_eq!(mode & 0o7777, 0o755);
        }
    }
}
