use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
    sync::atomic::Ordering,
};

use rust_tool_installer::{Installer, InstallerError, OsInstallFileSystem};
use rust_tool_lock::Lockfile;
use rust_tool_model::Sha256Digest;
use serde_json::{Value, from_str};

use crate::support::{FailOnRenameFileSystem, FixtureFactory, FixtureRunner};

fn run_command(
    prefix: &Path,
    rustup_home: &Path,
    command: &str,
    arguments: &[&str],
    rustup_toolchain: Option<&str>,
) -> Output {
    let mut process = Command::new(prefix.join("bin").join(command));
    process
        .args(arguments)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", prefix.join("bin").display()),
        )
        .env("RUSTUP_HOME", rustup_home)
        .env("CARGO_HOME", prefix.join(".cargo"))
        .env_remove("RUSTUP_TOOLCHAIN");
    if let Some(toolchain) = rustup_toolchain {
        process.env("RUSTUP_TOOLCHAIN", toolchain);
    }
    process.output().expect("installed command runs")
}

#[tokio::test]
async fn installs_locked_commands_verifies_probes_and_publishes_toolchains() {
    let (fixture, installer) = FixtureFactory::create().installer();
    fixture
        .lock()
        .validate(fixture.config())
        .expect("fixture lock matches config");
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("locked profile installs");

    let release = fs::canonicalize(
        fixture
            .prefix()
            .join("opt/rust-tools/profiles/test/x86_64-unknown-linux-gnu/current"),
    )
    .expect("current release resolves");
    fs::set_permissions(&release, fs::Permissions::from_mode(0o700))
        .expect("release directory can be made private for the regression case");
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("existing release permissions are repaired");

    let stale_cargo_home = fixture.prefix().join(".cargo/bin");
    fs::create_dir_all(&stale_cargo_home).expect("stale Cargo home is created");
    for command in ["cargo-upgrade", "cargo-bloat"] {
        let path = stale_cargo_home.join(command);
        fs::write(&path, "#!/bin/sh\nprintf '%s\\n' 'stale 9.9.9'\n")
            .expect("stale Cargo subcommand is written");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
            .expect("stale Cargo subcommand is executable");
    }
    installer
        .verify(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("installed profile verifies");

    for command in [
        "cargo-add",
        "cargo-rm",
        "cargo-upgrade",
        "cargo-bloat",
        "rustup",
        "cargo",
        "rustc",
        "cargo-miri",
        "rustfmt",
        "cargo-fmt",
    ] {
        let path = fixture.prefix().join("bin").join(command);
        let metadata = fs::metadata(&path).expect("declared command is present");
        assert_ne!(
            metadata.permissions().mode() & 0o111,
            0,
            "{command} is executable"
        );
    }
    assert!(!fixture.prefix().join("bin/rustup-init").exists());
    assert!(!fixture.prefix().join("bin/miri").exists());
    assert!(
        fs::symlink_metadata(fixture.prefix().join("bin/rustc"))
            .expect("rustc alias exists")
            .file_type()
            .is_symlink()
    );

    let rustup_init = fixture
        .prefix()
        .join("opt/rust-tools/profiles/test/x86_64-unknown-linux-gnu/current/store/tools/rustup/1.29.3/x86_64-unknown-linux-gnu/rustup-init");
    assert!(rustup_init.is_file());
    assert!(
        fixture
            .rustup_home()
            .join("toolchains/stable-x86_64-unknown-linux-gnu")
            .is_dir()
    );
    assert!(
        fixture
            .rustup_home()
            .join("toolchains/nightly-x86_64-unknown-linux-gnu")
            .is_dir()
    );
    assert_eq!(
        fs::read_to_string(fixture.rustup_home().join(".fixture-default"))
            .expect("stable toolchain is selected as default"),
        "stable"
    );
    assert_eq!(
        fs::metadata(release)
            .expect("release metadata is readable")
            .permissions()
            .mode()
            & 0o755,
        0o755,
        "release directory is traversable by non-root users"
    );
}

#[tokio::test]
async fn rustup_home_publication_copies_entries_after_cross_device_rename() {
    let (fixture, initial_installer) = FixtureFactory::create().installer();
    initial_installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("initial profile installs");

    let (filesystem, failure_injected) =
        FailOnRenameFileSystem::cross_device_rustup_home_entry("toolchains");
    let installer =
        Installer::with_components(fixture.http_client(), filesystem, FixtureRunner::default());
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("Rustup home publishes after a cross-device rename");

    assert!(failure_injected.load(Ordering::SeqCst));
    assert!(
        fixture
            .rustup_home()
            .join("toolchains/stable-x86_64-unknown-linux-gnu")
            .is_dir()
    );
    assert!(
        fs::read_dir(fixture.rustup_home())
            .expect("Rustup home is readable")
            .all(|entry| !entry
                .expect("Rustup home entry is readable")
                .file_name()
                .to_string_lossy()
                .starts_with(".rust-tool-rustup-backup-"))
    );
}

#[tokio::test]
async fn nightly_only_profile_does_not_select_an_unlocked_stable_default() {
    let mut fixture = FixtureFactory::create();
    fixture.use_nightly_only_profile();
    let (fixture, installer) = fixture.installer();

    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("nightly-only profile installs without fetching stable");

    assert!(
        fixture
            .rustup_home()
            .join("toolchains/nightly-x86_64-unknown-linux-gnu")
            .is_dir()
    );
    assert!(
        !fixture
            .rustup_home()
            .join("toolchains/stable-x86_64-unknown-linux-gnu")
            .exists()
    );
    assert!(!fixture.rustup_home().join(".fixture-default").exists());
}

#[tokio::test]
async fn rustup_proxies_follow_native_toolchain_selection_for_miri() {
    let (fixture, installer) = FixtureFactory::create().installer();
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("locked profile installs");

    let direct = run_command(
        fixture.prefix(),
        fixture.rustup_home(),
        "cargo-miri",
        &[],
        None,
    );
    assert!(!direct.status.success());

    let nested = run_command(
        fixture.prefix(),
        fixture.rustup_home(),
        "cargo",
        &["miri"],
        None,
    );
    assert!(!nested.status.success());

    let selected = run_command(
        fixture.prefix(),
        fixture.rustup_home(),
        "cargo",
        &["+nightly", "miri"],
        None,
    );
    assert!(selected.status.success());
    assert_eq!(
        String::from_utf8_lossy(&selected.stdout).trim(),
        "cargo-miri-nightly"
    );
    let explicit_miri = run_command(
        fixture.prefix(),
        fixture.rustup_home(),
        "rustup",
        &["run", "nightly", "cargo-miri", "--version"],
        None,
    );
    assert!(explicit_miri.status.success());
    assert_eq!(
        String::from_utf8_lossy(&explicit_miri.stdout).trim(),
        "cargo-miri-nightly"
    );

    let overridden = run_command(
        fixture.prefix(),
        fixture.rustup_home(),
        "cargo",
        &["miri"],
        Some("stable"),
    );
    assert!(!overridden.status.success());
    assert!(String::from_utf8_lossy(&overridden.stderr).contains("Miri is not installed"));
}

#[tokio::test]
async fn rejects_immutable_manifest_digest_mismatch_before_publication() {
    let mut fixture = FixtureFactory::create();
    let mut value = from_str::<Value>(&fixture.lock().to_json().expect("lock serializes"))
        .expect("lock is JSON");
    value["toolchains"]["stable"]["manifest"]["sha256"] = Value::String("0".repeat(64));
    fixture.replace_lock(
        Lockfile::from_json(&value.to_string()).expect("lock with mismatched digest parses"),
    );
    let installer = Installer::with_components(
        fixture.http_client(),
        OsInstallFileSystem,
        FixtureRunner::default(),
    );

    let result = installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;

    assert!(matches!(
        result,
        Err(InstallerError::ChecksumMismatch { .. })
    ));
    assert!(!fixture.rustup_home().exists());
    assert!(!fixture.prefix().join("bin/rustc").exists());
}

#[tokio::test]
async fn verify_rejects_a_modified_effective_manifest_receipt() {
    let (fixture, installer) = FixtureFactory::create().installer();
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("locked profile installs");

    let receipt = fixture
        .rustup_home()
        .join(".rust-tool/manifests/stable/effective.toml");
    let mut contents = fs::read(&receipt).expect("channel manifest receipt is readable");
    contents.push(b'\n');
    fs::write(receipt, contents).expect("modified channel manifest receipt is written");

    let result = installer
        .verify(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;

    assert!(matches!(result, Err(InstallerError::Verification { .. })));
}

#[tokio::test]
async fn rejects_compiler_version_mismatch_before_publication() {
    let mut fixture = FixtureFactory::create();
    let mut value = from_str::<Value>(&fixture.lock().to_json().expect("lock serializes"))
        .expect("lock is JSON");
    value["toolchains"]["stable"]["version"] = Value::String("1.99.0".to_owned());
    value["toolchains"]["stable"]["compilerVersion"] = Value::String("1.99.0".to_owned());
    fixture.replace_lock(
        Lockfile::from_json(&value.to_string()).expect("lock with mismatched compiler parses"),
    );
    let installer = Installer::with_components(
        fixture.http_client(),
        OsInstallFileSystem,
        FixtureRunner::default(),
    );

    let result = installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;

    assert!(matches!(result, Err(InstallerError::Verification { .. })));
    assert!(!fixture.rustup_home().exists());
    assert!(!fixture.prefix().join("bin/rustc").exists());
}

#[tokio::test]
async fn rejects_missing_miri_component_before_publication() {
    let fixture = FixtureFactory::create();
    let installer = Installer::with_components(
        fixture.http_client(),
        OsInstallFileSystem,
        FixtureRunner::missing_miri(),
    );

    let result = installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;

    assert!(matches!(result, Err(InstallerError::Verification { .. })));
    assert!(!fixture.rustup_home().exists());
    assert!(!fixture.prefix().join("bin/rustc").exists());
}

#[tokio::test]
async fn rejects_missing_rust_target_before_publication() {
    let fixture = FixtureFactory::create();
    let installer = Installer::with_components(
        fixture.http_client(),
        OsInstallFileSystem,
        FixtureRunner::missing_target(),
    );

    let result = installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;

    assert!(matches!(result, Err(InstallerError::Verification { .. })));
    assert!(!fixture.rustup_home().exists());
    assert!(!fixture.prefix().join("bin/rustc").exists());
}

#[tokio::test]
async fn rejects_rustup_install_failure_before_publication() {
    let fixture = FixtureFactory::create();
    let installer = Installer::with_components(
        fixture.http_client(),
        OsInstallFileSystem,
        FixtureRunner::failing_toolchain_install(),
    );

    let result = installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;

    assert!(matches!(result, Err(InstallerError::Verification { .. })));
    assert!(!fixture.rustup_home().exists());
    assert!(!fixture.prefix().join("bin/rustc").exists());
}

#[tokio::test]
async fn checksum_failure_keeps_the_previous_profile_and_commands_untouched() {
    let mut fixture = FixtureFactory::create();
    let bad_digest = Sha256Digest::new("0".repeat(64)).expect("fixture digest is valid");
    let mut value = from_str::<Value>(&fixture.lock().to_json().expect("lock serializes"))
        .expect("lock is JSON");
    value["tools"]["cargo-edit"]["artifacts"]["x86_64-unknown-linux-gnu"]["sha256"] =
        Value::String(bad_digest.to_string());
    fixture.replace_lock(
        Lockfile::from_json(&value.to_string()).expect("lock with wrong artifact digest parses"),
    );

    let installer = Installer::with_components(
        fixture.http_client(),
        OsInstallFileSystem,
        FixtureRunner::default(),
    );
    let result = installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;
    assert!(matches!(
        result,
        Err(InstallerError::ChecksumMismatch { .. })
    ));
    assert!(!fixture.prefix().join("bin/cargo-add").exists());
    let profiles = fixture
        .prefix()
        .join("opt/rust-tools/profiles/test/x86_64-unknown-linux-gnu");
    assert!(!profiles.join("current").exists());
}

#[tokio::test]
async fn failed_publication_restores_current_and_removed_command_aliases() {
    let (mut fixture, installer) = FixtureFactory::create().installer();
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("initial profile installs");

    let profile_root = fixture
        .prefix()
        .join("opt/rust-tools/profiles/test/x86_64-unknown-linux-gnu");
    let current = profile_root.join("current");
    let previous_release = fs::read_link(&current).expect("initial current link exists");
    let rustup_marker = fixture.rustup_home().join("preserve-on-rollback");
    fs::write(&rustup_marker, "old Rustup home").expect("Rustup rollback marker is written");
    fixture.remove_cargo_bloat();
    let failing_installer = Installer::with_components(
        fixture.http_client(),
        FailOnRenameFileSystem::new(&current),
        FixtureRunner::default(),
    );
    let result = failing_installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await;
    assert!(matches!(result, Err(InstallerError::Verification { .. })));
    assert_eq!(
        fs::read_link(&current).expect("old current link is restored"),
        previous_release
    );
    assert!(
        fs::symlink_metadata(fixture.prefix().join("bin/cargo-bloat"))
            .expect("removed command alias is restored")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(rustup_marker).expect("old Rustup home is restored"),
        "old Rustup home"
    );
}

#[tokio::test]
async fn removing_a_configured_tool_removes_its_managed_command_alias() {
    let (mut fixture, installer) = FixtureFactory::create().installer();
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("initial profile installs");
    fixture.remove_cargo_bloat();
    installer
        .install(
            fixture.config(),
            fixture.lock(),
            fixture.plan(),
            fixture.options(),
        )
        .await
        .expect("updated profile installs");

    assert!(fs::symlink_metadata(fixture.prefix().join("bin/cargo-bloat")).is_err());
    assert!(
        fs::metadata(
            fixture
                .prefix()
                .join("opt/rust-tools/profiles/test/x86_64-unknown-linux-gnu/current")
        )
        .expect("new current release exists")
        .is_dir()
    );
}
