use std::{
    io::{Cursor, Write},
    process::Command,
};

use flate2::{Compression, write::GzEncoder};
use rust_tool_installer::InstallerError;
use tar::{Builder, EntryType, Header};

use crate::support::{Fixture, FixtureFactory};

#[derive(Clone, Copy)]
struct ArchiveFile<'a> {
    path: &'a str,
    content: &'a [u8],
}

fn valid_files() -> [ArchiveFile<'static>; 3] {
    [
        ArchiveFile {
            path: "bin/cargo-add",
            content: b"#!/bin/sh\nexit 0\n",
        },
        ArchiveFile {
            path: "bin/cargo-rm",
            content: b"#!/bin/sh\nexit 0\n",
        },
        ArchiveFile {
            path: "bin/cargo-upgrade",
            content: b"#!/bin/sh\nexit 0\n",
        },
    ]
}

fn gzip_tar(files: &[ArchiveFile<'_>]) -> Vec<u8> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut archive = Builder::new(encoder);
    append_files(&mut archive, files);
    archive
        .into_inner()
        .expect("tar archive closes")
        .finish()
        .expect("gzip archive closes")
}

fn append_files<W: Write>(archive: &mut Builder<W>, files: &[ArchiveFile<'_>]) {
    for file in files {
        let mut header = Header::new_gnu();
        header.set_size(file.content.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        archive
            .append_data(&mut header, file.path, Cursor::new(file.content))
            .expect("archive file appends");
    }
}

fn link_tar(path: &str, target: &str, kind: EntryType) -> Vec<u8> {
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
    append_files(&mut archive, &valid_files()[1..]);
    archive
        .into_inner()
        .expect("tar archive closes")
        .finish()
        .expect("gzip archive closes")
}

fn traversal_tar() -> Vec<u8> {
    let mut archive = Builder::new(Vec::new());
    append_files(&mut archive, &valid_files());
    let mut bytes = archive.into_inner().expect("tar archive closes");
    bytes[..100].fill(0);
    bytes[..9].copy_from_slice(b"../escape");
    bytes[148..156].fill(b' ');
    let checksum = bytes[..512].iter().map(|byte| *byte as u64).sum::<u64>();
    bytes[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&bytes).expect("archive compresses");
    encoder.finish().expect("gzip closes")
}

async fn install(archive: Vec<u8>) -> (Fixture, Result<(), InstallerError>) {
    let fixture = FixtureFactory::with_edit_archive(archive);
    let (fixture, installer) = fixture.installer();
    let result = installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;
    (fixture, result)
}

fn assert_unpublished(fixture: &Fixture) {
    assert!(!fixture.prefix().join("bin/cargo-add").exists());
    assert!(
        !fixture
            .prefix()
            .join("opt/rust-tools/profiles/test/x86_64-unknown-linux-gnu/current")
            .exists()
    );
}

#[tokio::test]
async fn rejects_path_traversal_and_external_symlink_or_hardlink_targets() {
    for archive in [
        traversal_tar(),
        link_tar("bin/cargo-add", "../../outside", EntryType::Symlink),
        link_tar("bin/cargo-add", "../../outside", EntryType::Link),
    ] {
        let (fixture, result) = install(archive).await;
        assert!(matches!(
            result,
            Err(InstallerError::UnsafeArchiveEntry { .. })
        ));
        assert_unpublished(&fixture);
    }
}

#[tokio::test]
async fn rejects_repeated_paths_and_missing_declared_binaries() {
    let valid = valid_files();
    let mut duplicate = valid_files().to_vec();
    duplicate.push(ArchiveFile {
        path: "bin/cargo-add",
        content: b"#!/bin/sh\nexit 1\n",
    });
    let (fixture, result) = install(gzip_tar(&duplicate)).await;
    assert!(matches!(
        result,
        Err(InstallerError::UnsafeArchiveEntry { .. })
    ));
    assert_unpublished(&fixture);

    let (fixture, result) = install(gzip_tar(&valid[1..])).await;
    assert!(matches!(result, Err(InstallerError::MissingBinary { .. })));
    assert_unpublished(&fixture);
}

#[tokio::test]
async fn rustup_install_initializes_native_toolchains_and_proxies() {
    let (fixture, installer) = FixtureFactory::create().installer();
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("profile installs");
    let rustup = fixture.prefix().join("bin/rustup");
    let output = Command::new(rustup)
        .arg("--version")
        .env("RUSTUP_HOME", fixture.rustup_home())
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", fixture.prefix().join("bin").display()),
        )
        .output()
        .expect("rustup version probe runs");
    assert!(output.status.success());
    let listing = Command::new(fixture.prefix().join("bin/rustup"))
        .args(["toolchain", "list"])
        .env("RUSTUP_HOME", fixture.rustup_home())
        .output()
        .expect("Rustup toolchain list runs");
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(listing.contains("stable-x86_64-unknown-linux-gnu"));
    assert!(listing.contains("nightly-x86_64-unknown-linux-gnu"));
    let store = fixture
        .prefix()
        .join("opt/rust-tools/profiles/test/x86_64-unknown-linux-gnu/current/store/tools/rustup/1.29.3/x86_64-unknown-linux-gnu/rustup-init");
    assert!(!store.with_extension("init-ran").exists());
}
