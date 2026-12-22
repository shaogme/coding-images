use std::fmt::Debug;

use rust_tool_model::{Architecture, CommandRegistry, OperatingSystem, ToolId};

use crate::{
    BinstallOverrides, ConfigError, ToolKind,
    schema::{RawConfig, ToolConfig, ToolchainComponent, ToolchainTrack},
};

pub(crate) struct Validator;

impl Validator {
    pub(crate) fn validate(raw: &RawConfig) -> Result<(), ConfigError> {
        if raw.schema_version() != 2 {
            return Err(ConfigError::invalid(
                "schema-version",
                format!("unsupported schema version {}", raw.schema_version()),
            ));
        }
        if !raw.binstall_metadata_version().version().pre.is_empty()
            || !raw.binstall_metadata_version().version().build.is_empty()
        {
            return Err(ConfigError::invalid(
                "binstall-metadata-version",
                "binstall metadata version must be a stable semantic version without prerelease or build metadata",
            ));
        }
        if !(1..=64).contains(&raw.download_concurrency()) {
            return Err(ConfigError::invalid(
                "download-concurrency",
                "download concurrency must be between 1 and 64",
            ));
        }
        if raw.supported_hosts().is_empty() {
            return Err(ConfigError::invalid(
                "supported-hosts",
                "at least one host must be declared",
            ));
        }
        Self::ensure_unique(raw.supported_hosts(), "supported-hosts")?;
        Self::validate_supported_hosts(raw)?;
        if raw.toolchains().is_empty() {
            return Err(ConfigError::invalid(
                "toolchains",
                "at least one toolchain must be declared",
            ));
        }
        if raw.profiles().is_empty() {
            return Err(ConfigError::invalid(
                "profiles",
                "at least one profile must be declared",
            ));
        }
        if raw.tools().is_empty() {
            return Err(ConfigError::invalid(
                "tools",
                "at least one tool must be declared",
            ));
        }

        Self::validate_toolchains(raw)?;
        Self::validate_profiles(raw)?;
        Self::validate_tools(raw)
    }

    fn validate_toolchains(raw: &RawConfig) -> Result<(), ConfigError> {
        for (toolchain_id, toolchain) in raw.toolchains() {
            let path = format!("toolchains.{toolchain_id}.components");
            Self::ensure_unique(toolchain.components(), &path)?;
            if toolchain.track() == ToolchainTrack::Stable
                && toolchain.components().contains(&ToolchainComponent::Miri)
            {
                return Err(ConfigError::invalid(
                    path,
                    "the miri component is only supported on the nightly track",
                ));
            }
        }
        Ok(())
    }

    fn validate_supported_hosts(raw: &RawConfig) -> Result<(), ConfigError> {
        let mut has_x86_64 = false;
        let mut has_aarch64 = false;
        for host in raw.supported_hosts() {
            let target = host.target();
            if target.operating_system() != OperatingSystem::Linux {
                return Err(ConfigError::invalid(
                    "supported-hosts",
                    format!("non-Linux host `{host}` is not supported by schema version 2"),
                ));
            }
            match target.architecture() {
                Architecture::X86_64 => has_x86_64 = true,
                Architecture::Aarch64(_) => has_aarch64 = true,
                architecture => {
                    return Err(ConfigError::invalid(
                        "supported-hosts",
                        format!("host architecture `{architecture}` is not supported in v1"),
                    ));
                }
            }
        }
        if !has_x86_64 || !has_aarch64 {
            return Err(ConfigError::invalid(
                "supported-hosts",
                "schema version 2 must include both x86_64 and aarch64 Linux hosts",
            ));
        }
        Ok(())
    }

    fn validate_profiles(raw: &RawConfig) -> Result<(), ConfigError> {
        for (profile_id, profile) in raw.profiles() {
            let path = format!("profiles.{profile_id}");
            if profile.toolchains().is_empty() {
                return Err(ConfigError::invalid(
                    format!("{path}.toolchains"),
                    "at least one toolchain must be selected",
                ));
            }
            Self::ensure_unique(profile.toolchains(), &format!("{path}.toolchains"))?;
            Self::ensure_unique(profile.rust_targets(), &format!("{path}.rust-targets"))?;
            for toolchain_id in profile.toolchains() {
                if !raw.toolchains().contains_key(toolchain_id) {
                    return Err(ConfigError::invalid(
                        format!("{path}.toolchains"),
                        format!("unknown toolchain `{toolchain_id}`"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate_tools(raw: &RawConfig) -> Result<(), ConfigError> {
        let mut commands = CommandRegistry::default();
        for (tool_id, tool) in raw.tools() {
            let path = format!("tools.{tool_id}");
            Self::validate_tool_shape(tool_id, tool, &path)?;
            Self::ensure_unique(tool.commands(), &format!("{path}.commands"))?;
            Self::ensure_unique(tool.profiles(), &format!("{path}.profiles"))?;
            Self::ensure_unique(tool.targets(), &format!("{path}.targets"))?;
            Self::validate_tool_profiles(raw, tool, &path)?;
            Self::validate_tool_targets(raw, tool, &path)?;
            Self::validate_version_probe(tool, &path)?;

            if tool.commands().is_empty() {
                return Err(ConfigError::invalid(
                    format!("{path}.commands"),
                    "at least one command must be declared",
                ));
            }
            for command in tool.commands() {
                commands
                    .claim(command.clone(), tool_id.clone())
                    .map_err(|error| {
                        ConfigError::invalid(format!("{path}.commands"), error.to_string())
                    })?;
            }
        }
        Ok(())
    }

    fn validate_tool_shape(
        tool_id: &ToolId,
        tool: &ToolConfig,
        path: &str,
    ) -> Result<(), ConfigError> {
        if tool.source_build_enabled() {
            return Err(ConfigError::invalid(
                format!("{path}.allow-source-build"),
                "source builds are forbidden; this manager installs prebuilt artifacts only",
            ));
        }
        if let Some(repository) = tool.repository() {
            Self::validate_repository(repository, &format!("{path}.repository"))?;
        }

        match tool.kind() {
            ToolKind::GithubRelease => {
                Self::require_repository(tool, path)?;
                Self::reject_crate_field(tool, path)?;
                Self::reject_strategies(tool, path)?;
                if tool.binstall().is_some() {
                    return Err(ConfigError::invalid(
                        format!("{path}.binstall"),
                        "binstall overrides are only valid for cargo-prebuilt tools",
                    ));
                }
            }
            ToolKind::CargoPrebuilt => {
                Self::require_crate_name(tool, path)?;
                Self::validate_strategies(tool, path)?;
                if let Some(overrides) = tool.binstall() {
                    Self::validate_binstall(overrides, path)?;
                    if tool.commands().len() > 1 && overrides.pkg_fmt() == Some("raw") {
                        return Err(ConfigError::invalid(
                            format!("{path}.binstall.pkg-fmt"),
                            "raw artifacts can only provide one command",
                        ));
                    }
                    if tool.commands().len() > 1
                        && overrides
                            .pkg_url()
                            .is_some_and(|template| Self::template_uses_variable(template, "bin"))
                    {
                        return Err(ConfigError::invalid(
                            format!("{path}.binstall.pkg-url"),
                            "a multi-command tool cannot use `{bin}` in pkg-url because each command would require a different artifact",
                        ));
                    }
                }
            }
            ToolKind::RustupDist => Self::validate_rustup(tool_id, tool, path)?,
        }
        Ok(())
    }

    fn validate_tool_profiles(
        raw: &RawConfig,
        tool: &ToolConfig,
        path: &str,
    ) -> Result<(), ConfigError> {
        if tool.profiles().is_empty() {
            return Err(ConfigError::invalid(
                format!("{path}.profiles"),
                "at least one profile must be declared",
            ));
        }
        for profile_id in tool.profiles() {
            if !raw.profiles().contains_key(profile_id) {
                return Err(ConfigError::invalid(
                    format!("{path}.profiles"),
                    format!("unknown profile `{profile_id}`"),
                ));
            }
        }
        Ok(())
    }

    fn validate_tool_targets(
        raw: &RawConfig,
        tool: &ToolConfig,
        path: &str,
    ) -> Result<(), ConfigError> {
        if tool.targets().is_empty() {
            return Err(ConfigError::invalid(
                format!("{path}.targets"),
                "at least one artifact target must be declared",
            ));
        }

        let mut mapped_targets = Vec::with_capacity(raw.supported_hosts().len());
        for host in raw.supported_hosts() {
            let artifact = host
                .artifact_triple(tool.artifact_libc())
                .map_err(|error| {
                    ConfigError::invalid(format!("{path}.artifact-libc"), error.to_string())
                })?;
            if !tool.targets().contains(&artifact) {
                return Err(ConfigError::invalid(
                    format!("{path}.targets"),
                    format!("host `{host}` maps to artifact `{artifact}`, which is not declared"),
                ));
            }
            mapped_targets.push(artifact);
        }
        for target in tool.targets() {
            if !mapped_targets.contains(target) {
                return Err(ConfigError::invalid(
                    format!("{path}.targets"),
                    format!("artifact target `{target}` is not mapped from a supported host"),
                ));
            }
        }
        Ok(())
    }

    fn validate_rustup(tool_id: &ToolId, tool: &ToolConfig, path: &str) -> Result<(), ConfigError> {
        if tool_id.as_str() != "rustup" {
            return Err(ConfigError::invalid(
                format!("{path}.kind"),
                "rustup-dist tools must use the `rustup` ID",
            ));
        }
        if tool.repository() != Some("rust-lang/rustup") {
            return Err(ConfigError::invalid(
                format!("{path}.repository"),
                "rustup-dist must use repository `rust-lang/rustup`",
            ));
        }
        Self::reject_crate_field(tool, path)?;
        Self::reject_strategies(tool, path)?;
        if tool.artifact_libc().is_some() {
            return Err(ConfigError::invalid(
                format!("{path}.artifact-libc"),
                "rustup artifacts must use the exact supported host triple",
            ));
        }
        if tool.commands().len() != 1 || tool.commands()[0].as_str() != "rustup" {
            return Err(ConfigError::invalid(
                format!("{path}.commands"),
                "rustup-dist must map exactly one `rustup` command",
            ));
        }
        if !tool.version().is_latest_stable() {
            return Err(ConfigError::invalid(
                format!("{path}.version"),
                "rustup-dist must track `latest-stable`",
            ));
        }
        if tool.binstall().is_some() {
            return Err(ConfigError::invalid(
                format!("{path}.binstall"),
                "binstall overrides are not valid for rustup-dist",
            ));
        }
        Ok(())
    }

    fn require_repository(tool: &ToolConfig, path: &str) -> Result<(), ConfigError> {
        if tool.repository().is_none() {
            return Err(ConfigError::invalid(
                format!("{path}.repository"),
                "this provider requires a GitHub owner/repository value",
            ));
        }
        Ok(())
    }

    fn reject_crate_field(tool: &ToolConfig, path: &str) -> Result<(), ConfigError> {
        if tool.crate_name().is_some() {
            return Err(ConfigError::invalid(
                format!("{path}.crate"),
                "the crate field is only valid for cargo-prebuilt tools",
            ));
        }
        Ok(())
    }

    fn require_crate_name(tool: &ToolConfig, path: &str) -> Result<(), ConfigError> {
        let Some(crate_name) = tool.crate_name() else {
            return Err(ConfigError::invalid(
                format!("{path}.crate"),
                "cargo-prebuilt requires a crate name",
            ));
        };
        let valid = !crate_name.is_empty()
            && crate_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
        if !valid {
            return Err(ConfigError::invalid(
                format!("{path}.crate"),
                format!("invalid Cargo crate name `{crate_name}`"),
            ));
        }
        Ok(())
    }

    fn validate_repository(repository: &str, path: &str) -> Result<(), ConfigError> {
        let mut parts = repository.split('/');
        let owner = parts.next().unwrap_or_default();
        let name = parts.next().unwrap_or_default();
        let valid_part = |part: &str| {
            !part.is_empty()
                && part.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte == b'.'
                })
        };
        if !valid_part(owner) || !valid_part(name) || parts.next().is_some() {
            return Err(ConfigError::invalid(
                path,
                format!("expected a GitHub owner/repository, got `{repository}`"),
            ));
        }
        Ok(())
    }

    fn validate_strategies(tool: &ToolConfig, path: &str) -> Result<(), ConfigError> {
        let Some(strategies) = tool.strategies() else {
            return Err(ConfigError::invalid(
                format!("{path}.strategies"),
                "cargo-prebuilt requires at least one prebuilt resolution strategy",
            ));
        };
        if strategies.is_empty() {
            return Err(ConfigError::invalid(
                format!("{path}.strategies"),
                "at least one prebuilt resolution strategy must be declared",
            ));
        }
        Self::ensure_unique(strategies, &format!("{path}.strategies"))?;
        Ok(())
    }

    fn reject_strategies(tool: &ToolConfig, path: &str) -> Result<(), ConfigError> {
        if tool.strategies().is_some() {
            return Err(ConfigError::invalid(
                format!("{path}.strategies"),
                "strategies are only valid for cargo-prebuilt tools",
            ));
        }
        Ok(())
    }

    fn validate_binstall(overrides: &BinstallOverrides, path: &str) -> Result<(), ConfigError> {
        if let Some(package_url) = overrides.pkg_url() {
            Self::validate_template(package_url, &format!("{path}.binstall.pkg-url"))?;
            let authority = package_url
                .strip_prefix("https://")
                .and_then(|remainder| remainder.split('/').next())
                .unwrap_or_default();
            let static_authority = !authority.is_empty()
                && authority
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':'));
            if !package_url.starts_with("https://") || !static_authority {
                return Err(ConfigError::invalid(
                    format!("{path}.binstall.pkg-url"),
                    "package URL must use HTTPS and a static host name",
                ));
            }
        }
        if let Some(package_format) = overrides.pkg_fmt()
            && !matches!(
                package_format,
                "raw" | "tar.gz" | "tgz" | "tar.xz" | "txz" | "zip"
            )
        {
            return Err(ConfigError::invalid(
                format!("{path}.binstall.pkg-fmt"),
                format!("unsupported archive format `{package_format}`"),
            ));
        }
        if let Some(binary_dir) = overrides.bin_dir() {
            Self::validate_template(binary_dir, &format!("{path}.binstall.bin-dir"))?;
            let safe_path = !binary_dir.starts_with('/')
                && !binary_dir.contains('\\')
                && !binary_dir.contains(':')
                && !binary_dir.chars().any(char::is_control)
                && binary_dir.split('/').all(|component| {
                    !component.is_empty() && component != "." && component != ".."
                });
            let has_binary_placeholder = binary_dir.split('/').next_back() == Some("{bin}");
            let has_one_binary_placeholder = binary_dir.matches("{bin}").count() == 1;
            if !safe_path || !has_binary_placeholder || !has_one_binary_placeholder {
                return Err(ConfigError::invalid(
                    format!("{path}.binstall.bin-dir"),
                    "binary path must be a safe relative template ending in `{bin}`",
                ));
            }
        }
        Ok(())
    }

    fn validate_template(value: &str, path: &str) -> Result<(), ConfigError> {
        const VARIABLES: [&str; 14] = [
            "name",
            "version",
            "repo",
            "subcrate",
            "bin",
            "target",
            "archive-suffix",
            "archive-format",
            "binary-ext",
            "target-family",
            "os-name",
            "target-arch",
            "target-libc",
            "target-vendor",
        ];

        if value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
        {
            return Err(ConfigError::invalid(
                path,
                "template cannot contain whitespace or control characters",
            ));
        }
        let mut remainder = value;
        while let Some(open) = remainder.find('{') {
            if remainder[..open].contains('}') {
                return Err(ConfigError::invalid(path, "malformed template braces"));
            }
            let after_open = &remainder[open + 1..];
            let Some(close) = after_open.find('}') else {
                return Err(ConfigError::invalid(path, "unclosed template variable"));
            };
            let variable = &after_open[..close];
            if !VARIABLES.contains(&variable) {
                return Err(ConfigError::invalid(
                    path,
                    format!("unsupported template variable `{{{variable}}}`"),
                ));
            }
            remainder = &after_open[close + 1..];
        }
        if remainder.contains('}') {
            return Err(ConfigError::invalid(path, "malformed template braces"));
        }
        Ok(())
    }

    fn template_uses_variable(template: &str, variable: &str) -> bool {
        let mut characters = template.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                characters.next();
                continue;
            }
            if character != '{' {
                continue;
            }
            let mut name = String::new();
            for next in characters.by_ref() {
                if next == '}' {
                    break;
                }
                name.push(next);
            }
            if name == variable {
                return true;
            }
        }
        false
    }

    fn validate_version_probe(tool: &ToolConfig, path: &str) -> Result<(), ConfigError> {
        let probe = tool.version_probe();
        if probe.arguments().is_empty()
            || probe
                .arguments()
                .iter()
                .any(|argument| argument.is_empty() || argument.contains('\0'))
        {
            return Err(ConfigError::invalid(
                format!("{path}.version-probe.argv"),
                "version probe argv must contain non-empty arguments",
            ));
        }
        let direct_match = probe.command().is_some_and(|command| {
            tool.commands()
                .iter()
                .any(|declared| declared.as_str() == command)
        });
        let cargo_match = probe.command() == Some("cargo")
            && probe.arguments().get(1).is_some_and(|subcommand| {
                let command_name = format!("cargo-{subcommand}");
                tool.commands()
                    .iter()
                    .any(|declared| declared.as_str() == command_name)
            });
        if !direct_match && !cargo_match {
            return Err(ConfigError::invalid(
                format!("{path}.version-probe.argv"),
                "probe must invoke a declared command or its Cargo subcommand",
            ));
        }
        Ok(())
    }

    fn ensure_unique<T: Debug + PartialEq>(values: &[T], path: &str) -> Result<(), ConfigError> {
        for (index, value) in values.iter().enumerate() {
            if values[..index].contains(value) {
                return Err(ConfigError::invalid(
                    path,
                    format!("duplicate value `{value:?}`"),
                ));
            }
        }
        Ok(())
    }
}
