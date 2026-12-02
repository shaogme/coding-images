use std::{
    env,
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use async_trait::async_trait;
use hex::encode;
use rust_tool_installer::{CommandOutput, CommandRequest, CommandRunner, ProcessCommandRunner};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Default)]
pub(super) struct FixtureRunner {
    fail_toolchain_install: bool,
    missing_miri: bool,
    missing_target: bool,
}

const RUSTUP_PROXY_SCRIPT: &str = r#"#!/bin/sh
set -eu
name=${0##*/}
selected=${RUSTUP_TOOLCHAIN:-stable}
case "${1-}" in +*) selected=${1#+}; shift;; esac
host=$(cat "$RUSTUP_HOME/.fixture-host")
version=1.80.0
if [ "$selected" = nightly ]; then version=1.81.0-nightly; fi
case "$name" in
  rustup)
    case "${1-}" in
      --version) printf '%s\n' 'rustup 1.29.3';;
      toolchain) case "${2-}" in list) printf '%s\n' "stable-$host (default)" "nightly-$host";; *) exit 2;; esac;;
      run) selected=$2; shift 2; if [ "${1-}" = miri ]; then [ "$selected" = nightly ] || exit 1; printf '%s-%s\n' miri "$selected"; else RUSTUP_TOOLCHAIN=$selected exec "$@"; fi;;
      *) exit 2;;
    esac;;
  cargo)
    case "${1-}" in
      upgrade) shift; exec cargo-upgrade "$@";;
      bloat) shift; exec cargo-bloat "$@";;
      miri) [ "$selected" = nightly ] || { echo 'Miri is not installed for this toolchain' >&2; exit 1; }; RUSTUP_TOOLCHAIN=$selected exec cargo-miri "$@";;
      --version) printf 'cargo %s\n' "$version";;
      *) printf 'cargo %s\n' "$version";;
    esac;;
  rustc) case "${1-}" in
      --version) printf 'rustc %s\n' "$version";;
      --print) target=${4-}; printf '%s\n' "$RUSTUP_HOME/toolchains/$selected-$host/lib/rustlib/$target/lib";;
      *) exit 2;;
    esac;;
  cargo-miri|miri) [ "$selected" = nightly ] || { echo 'Miri is not installed for this toolchain' >&2; exit 1; }; printf '%s-%s\n' "$name" "$selected";;
  *) printf '%s\n' "$name";;
esac
"#;

#[async_trait]
impl CommandRunner for FixtureRunner {
    async fn run(&self, request: &CommandRequest) -> Result<CommandOutput, String> {
        let program = request
            .program()
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if matches!(program, "rustup-init" | "rustup") {
            Self::verify_nix_loader_environment(request)?;
        }
        if program == "rustup-init" {
            self.bootstrap(request)?;
            return Ok(CommandOutput::new(true, "0", "", ""));
        }
        if program == "rustup" {
            return self.rustup(request);
        }
        if program == "rustc" {
            return self.rustc(request);
        }
        ProcessCommandRunner.run(request).await
    }
}

impl FixtureRunner {
    fn verify_nix_loader_environment(request: &CommandRequest) -> Result<(), String> {
        for key in ["NIX_LD", "NIX_LD_LIBRARY_PATH"] {
            if let Some(value) = env::var_os(key)
                && request.environment().get(OsStr::new(key)) != Some(&value)
            {
                return Err(format!("{key} was not preserved for Rustup"));
            }
        }
        Ok(())
    }

    pub(super) fn failing_toolchain_install() -> Self {
        Self {
            fail_toolchain_install: true,
            ..Self::default()
        }
    }

    pub(super) fn missing_miri() -> Self {
        Self {
            missing_miri: true,
            ..Self::default()
        }
    }

    pub(super) fn missing_target() -> Self {
        Self {
            missing_target: true,
            ..Self::default()
        }
    }

    fn bootstrap(&self, request: &CommandRequest) -> Result<(), String> {
        let rustup_home = Self::environment_path(request, "RUSTUP_HOME")?;
        let cargo_home = Self::environment_path(request, "CARGO_HOME")?;
        let host = request
            .arguments()
            .windows(2)
            .find(|pair| pair[0] == "--default-host")
            .map(|pair| pair[1].to_string_lossy().into_owned())
            .ok_or_else(|| "bootstrap host is missing".to_owned())?;
        fs::create_dir_all(rustup_home.join("toolchains")).map_err(|error| error.to_string())?;
        fs::write(rustup_home.join(".fixture-host"), host).map_err(|error| error.to_string())?;
        let bin = cargo_home.join("bin");
        fs::create_dir_all(&bin).map_err(|error| error.to_string())?;
        self.write_binary(&bin.join("rustup"), RUSTUP_PROXY_SCRIPT.as_bytes())
    }

    fn rustup(&self, request: &CommandRequest) -> Result<CommandOutput, String> {
        let args = request
            .arguments()
            .iter()
            .map(|argument| {
                argument
                    .to_str()
                    .ok_or_else(|| "Rustup fixture arguments must be UTF-8".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let is_install = args.starts_with(&["toolchain", "install"]);
        if request
            .environment()
            .contains_key(OsStr::new("RUSTUP_DIST_SERVER"))
            != is_install
        {
            return Err("RUSTUP_DIST_SERVER is only valid for toolchain install".to_owned());
        }
        let rustup_home = Self::environment_path(request, "RUSTUP_HOME")?;
        let host_path = rustup_home.join(".fixture-host");
        if !host_path.exists() {
            fs::write(&host_path, "x86_64-unknown-linux-gnu").map_err(|error| error.to_string())?;
        }
        let host = fs::read_to_string(host_path).map_err(|error| error.to_string())?;
        match args.as_slice() {
            [command] if *command == "--version" => {
                Ok(CommandOutput::new(true, "0", "rustup 1.29.3\n", ""))
            }
            ["set", "auto-self-update", "disable"] => {
                fs::write(
                    rustup_home.join(".fixture-auto-self-update-disabled"),
                    "disabled",
                )
                .map_err(|error| error.to_string())?;
                Ok(CommandOutput::new(true, "0", "", ""))
            }
            ["set", "auto-install", "disable"] => {
                fs::write(
                    rustup_home.join(".fixture-auto-install-disabled"),
                    "disabled",
                )
                .map_err(|error| error.to_string())?;
                Ok(CommandOutput::new(true, "0", "", ""))
            }
            ["toolchain", "install", channel, ..] => {
                if self.fail_toolchain_install {
                    return Ok(CommandOutput::new(
                        false,
                        "1",
                        "",
                        "injected Rustup toolchain install failure",
                    ));
                }
                if !rustup_home
                    .join(".fixture-auto-self-update-disabled")
                    .is_file()
                    || !rustup_home.join(".fixture-auto-install-disabled").is_file()
                    || !args.contains(&"--no-self-update")
                {
                    return Err("Rustup automatic updates or installs were not disabled".to_owned());
                }
                let server = request
                    .environment()
                    .get(OsStr::new("RUSTUP_DIST_SERVER"))
                    .ok_or_else(|| {
                        "RUSTUP_DIST_SERVER was not set for toolchain install".to_owned()
                    })?
                    .to_string_lossy()
                    .into_owned();
                let mirror = PathBuf::from(
                    server
                        .strip_prefix("file://")
                        .ok_or_else(|| "distribution server is not a file URL".to_owned())?,
                );
                let channel_manifest = mirror
                    .join("dist")
                    .join(format!("channel-rust-{channel}.toml"));
                let manifest = fs::read(&channel_manifest).map_err(|error| error.to_string())?;
                let checksum_path = channel_manifest.with_extension("toml.sha256");
                let checksum =
                    fs::read_to_string(checksum_path).map_err(|error| error.to_string())?;
                let expected = encode(Sha256::digest(&manifest));
                if checksum.split_whitespace().next() != Some(expected.as_str()) {
                    return Err("local channel manifest checksum is invalid".to_owned());
                }
                let expected_components = if *channel == "stable" {
                    ["clippy", "rustfmt"].as_slice()
                } else {
                    ["clippy", "miri", "rustfmt"].as_slice()
                };
                for component in expected_components {
                    if !args
                        .windows(2)
                        .any(|pair| pair[0] == "--component" && pair[1] == *component)
                    {
                        return Err(format!(
                            "locked component `{component}` was not passed to install"
                        ));
                    }
                }
                if !args
                    .windows(2)
                    .any(|pair| pair[0] == "--target" && pair[1] == "wasm32-unknown-unknown")
                {
                    return Err("locked target was not passed to install".to_owned());
                }
                let toolchain = rustup_home
                    .join("toolchains")
                    .join(format!("{channel}-{host}"));
                let rustlib = toolchain.join("lib/rustlib");
                fs::create_dir_all(rustlib.join(&host).join("lib"))
                    .map_err(|error| error.to_string())?;
                fs::write(rustlib.join("multirust-channel-manifest.toml"), manifest)
                    .map_err(|error| error.to_string())?;
                for pair in args.windows(2) {
                    if pair[0] == "--target" {
                        if self.missing_target && pair[1] == "wasm32-unknown-unknown" {
                            continue;
                        }
                        fs::create_dir_all(rustlib.join(pair[1]).join("lib"))
                            .map_err(|error| error.to_string())?;
                    }
                }
                fs::write(
                    rustup_home.join(format!(".fixture-install-{channel}")),
                    args.join(" "),
                )
                .map_err(|error| error.to_string())?;
                Ok(CommandOutput::new(true, "0", "", ""))
            }
            ["default", channel] => {
                let toolchain = rustup_home
                    .join("toolchains")
                    .join(format!("{channel}-{host}"));
                if !toolchain.is_dir() {
                    return Ok(CommandOutput::new(
                        false,
                        "1",
                        "",
                        format!("toolchain `{channel}` is not installed"),
                    ));
                }
                fs::write(rustup_home.join(".fixture-default"), channel)
                    .map_err(|error| error.to_string())?;
                Ok(CommandOutput::new(true, "0", "", ""))
            }
            ["toolchain", "list"] => {
                let mut lines = Vec::new();
                let default = fs::read_to_string(rustup_home.join(".fixture-default")).ok();
                for channel in ["stable", "nightly"] {
                    let name = format!("{channel}-{host}");
                    if rustup_home.join("toolchains").join(&name).is_dir() {
                        let suffix = if default.as_deref() == Some(channel) {
                            " (default)"
                        } else {
                            ""
                        };
                        lines.push(format!("{name}{suffix}"));
                    }
                }
                Ok(CommandOutput::new(true, "0", lines.join("\n") + "\n", ""))
            }
            ["component", "list", "--installed", "--toolchain", channel] => {
                let mut components = ["cargo", "rustc", "rust-std", "clippy", "rustfmt"]
                    .into_iter()
                    .map(|component| format!("{component}-{host}"))
                    .collect::<Vec<_>>();
                components.push("rust-src".to_owned());
                if *channel == "nightly" && !self.missing_miri {
                    components.push(format!("miri-{host}"));
                }
                Ok(CommandOutput::new(
                    true,
                    "0",
                    components.join("\n") + "\n",
                    "",
                ))
            }
            ["target", "list", "--installed", "--toolchain", channel] => {
                let path = rustup_home
                    .join("toolchains")
                    .join(format!("{channel}-{host}"))
                    .join("lib/rustlib");
                let targets = fs::read_dir(path)
                    .map_err(|error| error.to_string())?
                    .filter_map(Result::ok)
                    .filter(|entry| entry.path().is_dir())
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .collect::<Vec<_>>();
                Ok(CommandOutput::new(true, "0", targets.join("\n") + "\n", ""))
            }
            ["run", channel, "rustc", "--version"] => Ok(CommandOutput::new(
                true,
                "0",
                format!("rustc {}\n", compiler_version(channel)),
                "",
            )),
            _ => Ok(CommandOutput::new(
                false,
                "1",
                "",
                "unsupported Rustup fixture command",
            )),
        }
    }

    fn rustc(&self, request: &CommandRequest) -> Result<CommandOutput, String> {
        let args = request
            .arguments()
            .iter()
            .map(|argument| {
                argument
                    .to_str()
                    .ok_or_else(|| "rustc fixture arguments must be UTF-8".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let channel = args
            .iter()
            .find_map(|argument| argument.strip_prefix('+'))
            .unwrap_or("stable");
        let remaining = args
            .iter()
            .copied()
            .filter(|argument| !argument.starts_with('+'))
            .collect::<Vec<_>>();
        if remaining
            .first()
            .is_some_and(|argument| *argument == "--version")
        {
            return Ok(CommandOutput::new(
                true,
                "0",
                format!("rustc {}\n", compiler_version(channel)),
                "",
            ));
        }
        if remaining
            .first()
            .is_some_and(|argument| *argument == "--print")
        {
            let target = Self::option_value(&remaining, "--target")?;
            let rustup_home = Self::environment_path(request, "RUSTUP_HOME")?;
            let host = fs::read_to_string(rustup_home.join(".fixture-host"))
                .map_err(|error| error.to_string())?;
            let path = rustup_home
                .join("toolchains")
                .join(format!("{channel}-{host}"))
                .join("lib/rustlib")
                .join(target)
                .join("lib");
            return Ok(CommandOutput::new(
                true,
                "0",
                format!("{}\n", path.display()),
                "",
            ));
        }
        Ok(CommandOutput::new(
            false,
            "1",
            "",
            "unsupported rustc fixture command",
        ))
    }

    fn environment_path(request: &CommandRequest, key: &str) -> Result<PathBuf, String> {
        request
            .environment()
            .iter()
            .find(|(name, _)| name.to_string_lossy() == key)
            .map(|(_, value)| PathBuf::from(value))
            .ok_or_else(|| format!("{key} is missing"))
    }

    fn option_value<'a>(arguments: &'a [&str], option: &str) -> Result<&'a str, String> {
        arguments
            .iter()
            .position(|argument| *argument == option)
            .and_then(|index| arguments.get(index + 1))
            .copied()
            .ok_or_else(|| format!("{option} value is missing"))
    }

    fn write_binary(&self, path: &Path, content: &[u8]) -> Result<(), String> {
        fs::write(path, content).map_err(|error| error.to_string())?;
        let mut permissions = fs::metadata(path)
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).map_err(|error| error.to_string())
    }
}

fn compiler_version(channel: &str) -> &'static str {
    match channel {
        "stable" => "1.80.0",
        "nightly" => "1.81.0-nightly",
        _ => "0.0.0",
    }
}
