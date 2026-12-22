use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use rust_tool_config::Config;
use rust_tool_lock::Lockfile;
use tempfile::{TempDir, tempdir};

const CONFIG_FIXTURE: &str = include_str!("../../../fixtures/cli-config.toml");
const LOCK_FIXTURE: &str = include_str!("../../../fixtures/lock-v4.json");

struct CliFixture {
    directory: TempDir,
    config_path: PathBuf,
    lock_path: PathBuf,
}

impl CliFixture {
    fn new() -> Self {
        let directory = tempdir().expect("temporary directory is created");
        let config_path = directory.path().join("rust-tools.toml");
        let lock_path = directory.path().join("rust-tools.lock.json");
        let config = Config::from_toml(CONFIG_FIXTURE).expect("config fixture is valid");
        let digest = Lockfile::digest_for_config(&config);
        let lock = LOCK_FIXTURE.replace(
            "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            &digest,
        );
        fs::write(&config_path, CONFIG_FIXTURE).expect("config fixture is written");
        fs::write(&lock_path, lock).expect("lock fixture is written");
        Self {
            directory,
            config_path,
            lock_path,
        }
    }

    fn command(&self, arguments: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rust-tool"));
        command.current_dir(self.directory.path()).args(arguments);
        command.output().expect("rust-tool process starts")
    }

    fn config_path(&self) -> &Path {
        &self.config_path
    }

    fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

#[test]
fn help_lists_commands_and_default_paths() {
    let output = Command::new(env!("CARGO_BIN_EXE_rust-tool"))
        .arg("--help")
        .output()
        .expect("rust-tool process starts");
    let help = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success());
    assert!(help.contains("validate"));
    assert!(help.contains("install"));
    assert!(help.contains("verify"));
    assert!(help.contains("list"));
    assert!(help.contains("tooling/rust-tools.toml"));
    assert!(help.contains("tooling/rust-tools.lock.json"));
}

#[test]
fn validate_check_and_list_work_offline_with_a_locked_fixture() {
    let fixture = CliFixture::new();
    let config = fixture.config_path().display().to_string();
    let lock = fixture.lock_path().display().to_string();
    let validate = fixture.command(&["validate", "--config", &config, "--lock", &lock]);
    let check = fixture.command(&["lock", "check", "--config", &config, "--lock", &lock]);
    let list = fixture.command(&[
        "list",
        "--profile",
        "rust-common",
        "--config",
        &config,
        "--lock",
        &lock,
    ]);

    assert!(validate.status.success(), "{}", stderr(&validate));
    assert!(check.status.success(), "{}", stderr(&check));
    assert!(list.status.success(), "{}", stderr(&list));
    assert!(String::from_utf8_lossy(&validate.stdout).contains("config and lock are valid"));
    assert!(String::from_utf8_lossy(&check.stdout).contains("lock is valid"));
    assert!(String::from_utf8_lossy(&list.stdout).contains("tool rustup 1.29.0 commands=rustup"));
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("toolchain stable 1.80.0 compiler=1.80.0")
    );
}

#[test]
fn invalid_config_and_profile_return_actionable_errors() {
    let fixture = CliFixture::new();
    fs::write(
        fixture.config_path(),
        "schema-version = 3\nbinstall-metadata-version = \"1.30.0\"\n",
    )
    .expect("invalid config is written");
    let config = fixture.config_path().display().to_string();
    let lock = fixture.lock_path().display().to_string();
    let invalid_config = fixture.command(&["validate", "--config", &config, "--lock", &lock]);
    assert_eq!(invalid_config.status.code(), Some(1));
    assert!(stderr(&invalid_config).contains("invalid config"));

    fs::write(fixture.config_path(), CONFIG_FIXTURE).expect("valid config is restored");
    let invalid_profile = fixture.command(&[
        "list",
        "--profile",
        "missing-profile",
        "--config",
        &config,
        "--lock",
        &lock,
    ]);
    assert_eq!(invalid_profile.status.code(), Some(1));
    assert!(stderr(&invalid_profile).contains("unknown profile `missing-profile`"));

    fs::write(fixture.lock_path(), "not json\n").expect("invalid lock is written");
    let invalid_lock = fixture.command(&["lock", "check", "--config", &config, "--lock", &lock]);
    assert_eq!(invalid_lock.status.code(), Some(1));
    assert!(stderr(&invalid_lock).contains("failed to read lock"));
    assert!(stderr(&invalid_lock).contains("failed to parse rust-tool lock JSON"));
}

#[test]
fn update_options_are_available_without_running_a_provider() {
    let output = Command::new(env!("CARGO_BIN_EXE_rust-tool"))
        .args(["lock", "update", "--help"])
        .output()
        .expect("rust-tool process starts");
    let help = String::from_utf8_lossy(&output.stdout);

    assert!(output.status.success());
    assert!(help.contains("--tool"));
    assert!(help.contains("--artifact-target"));
    assert!(help.contains("--check"));
}

#[test]
fn install_and_verify_help_expose_profile_host_and_prefix() {
    for command_name in ["install", "verify"] {
        let output = Command::new(env!("CARGO_BIN_EXE_rust-tool"))
            .args([command_name, "--help"])
            .output()
            .expect("rust-tool process starts");
        let help = String::from_utf8_lossy(&output.stdout);

        assert!(output.status.success());
        assert!(help.contains("--profile"));
        assert!(help.contains("--host"));
        assert!(help.contains("--prefix"));
        assert!(help.contains("/usr/local"));
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
