use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    str::{FromStr, from_utf8},
};

use rust_tool_config::{
    Config, ResolutionStrategy, ToolConfig, ToolKind, ToolchainComponent, ToolchainTrack,
    VersionPolicy,
};
use rust_tool_model::{
    ArchiveFormat, ArtifactTriple, HostTriple, ResolutionSource, SemverVersion, Sha256Digest,
    TargetTriple, ToolId, ToolchainId,
};

use crate::{
    lock::LockError,
    schema::{LockedComponent, ToolArtifactLock, ToolLock, ToolchainHostLock, ToolchainLock},
};

pub(crate) struct LockValidationInput<'a> {
    pub schema_version: u32,
    pub config_digest: &'a str,
    pub generated_at: &'a str,
    pub host_targets: &'a [HostTriple],
    pub toolchains: &'a BTreeMap<ToolchainId, ToolchainLock>,
    pub tools: &'a BTreeMap<ToolId, ToolLock>,
}

pub(crate) struct LockValidator;

impl LockValidator {
    pub(crate) fn validate(
        input: LockValidationInput<'_>,
        config: &Config,
        expected_digest: &str,
    ) -> Result<(), LockError> {
        Self::validate_metadata(&input)?;
        if input.config_digest != expected_digest {
            return Err(LockError::invalid(
                "configDigest",
                format!(
                    "lock was generated for {}, current config is {expected_digest}",
                    input.config_digest
                ),
            ));
        }

        Self::validate_hosts(&input, config)?;
        Self::validate_toolchains(&input, config)?;
        Self::validate_tools(&input, config)
    }

    pub(crate) fn validate_metadata(input: &LockValidationInput<'_>) -> Result<(), LockError> {
        if input.schema_version != 4 {
            return Err(LockError::invalid(
                "schemaVersion",
                format!("unsupported lock schema version {}", input.schema_version),
            ));
        }
        Self::validate_digest(input.config_digest)?;
        Self::validate_timestamp(input.generated_at)
    }

    fn validate_digest(value: &str) -> Result<(), LockError> {
        let Some(digest) = value.strip_prefix("sha256:") else {
            return Err(LockError::invalid(
                "configDigest",
                "expected `sha256:` followed by 64 lowercase hexadecimal characters",
            ));
        };
        Sha256Digest::new(digest.to_owned())
            .map_err(|error| LockError::invalid("configDigest", error.to_string()))?;
        Ok(())
    }

    fn validate_timestamp(value: &str) -> Result<(), LockError> {
        let bytes = value.as_bytes();
        let delimiter_positions = [4, 7, 10, 13, 16];
        let expected_delimiters = *b"--T::";
        if bytes.len() < 20
            || delimiter_positions
                .iter()
                .zip(expected_delimiters)
                .any(|(position, expected)| bytes.get(*position) != Some(&expected))
            || ![0..4, 5..7, 8..10, 11..13, 14..16, 17..19]
                .iter()
                .all(|range| bytes[range.clone()].iter().all(u8::is_ascii_digit))
        {
            return Err(LockError::invalid(
                "generatedAt",
                "expected an RFC 3339 timestamp",
            ));
        }

        let number = |range: Range<usize>| {
            value[range]
                .parse::<u32>()
                .expect("timestamp digit ranges were checked")
        };
        let year = number(0..4);
        let month = number(5..7);
        let day = number(8..10);
        let hour = number(11..13);
        let minute = number(14..16);
        let second = number(17..19);
        let month_days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
            2 => 28,
            _ => 0,
        };
        if day == 0 || day > month_days || hour > 23 || minute > 59 || second > 60 {
            return Err(LockError::invalid(
                "generatedAt",
                "timestamp contains an out-of-range date or time",
            ));
        }

        let timezone_start = if bytes.get(19) == Some(&b'.') {
            let mut index = 20;
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
            if index == 20 {
                return Err(LockError::invalid(
                    "generatedAt",
                    "fractional seconds must contain at least one digit",
                ));
            }
            index
        } else {
            19
        };
        Self::validate_timezone(&bytes[timezone_start..])
    }

    fn validate_timezone(timezone: &[u8]) -> Result<(), LockError> {
        let valid_utc = timezone == b"Z";
        let valid_offset = timezone.len() == 6
            && matches!(timezone[0], b'+' | b'-')
            && timezone[3] == b':'
            && timezone[1..3].iter().all(u8::is_ascii_digit)
            && timezone[4..6].iter().all(u8::is_ascii_digit)
            && from_utf8(&timezone[1..3])
                .ok()
                .and_then(|hour| hour.parse::<u8>().ok())
                .is_some_and(|hour| hour <= 23)
            && from_utf8(&timezone[4..6])
                .ok()
                .and_then(|minute| minute.parse::<u8>().ok())
                .is_some_and(|minute| minute <= 59);
        if valid_utc || valid_offset {
            Ok(())
        } else {
            Err(LockError::invalid(
                "generatedAt",
                "timestamp must end in `Z` or a numeric UTC offset",
            ))
        }
    }

    fn validate_hosts(input: &LockValidationInput<'_>, config: &Config) -> Result<(), LockError> {
        let actual = Self::unique_names(
            input.host_targets.iter().map(ToString::to_string),
            "hostTargets",
        )?;
        let expected = Self::unique_names(
            config.supported_hosts().iter().map(ToString::to_string),
            "supported-hosts",
        )?;
        if actual != expected {
            return Err(LockError::invalid(
                "hostTargets",
                format!("expected hosts {expected:?}, found {actual:?}"),
            ));
        }
        Ok(())
    }

    fn validate_toolchains(
        input: &LockValidationInput<'_>,
        config: &Config,
    ) -> Result<(), LockError> {
        Self::validate_map_keys(
            input.toolchains.keys().map(ToString::to_string),
            config.toolchains().keys().map(ToString::to_string),
            "toolchains",
        )?;
        let target_sets = Self::required_targets(config);
        for (toolchain_id, toolchain_config) in config.toolchains() {
            let lock = &input.toolchains[toolchain_id];
            let path = format!("toolchains.{toolchain_id}");
            Self::validate_toolchain_version(toolchain_config.track(), lock, &path)?;
            Self::validate_distribution_component(&lock.manifest, &format!("{path}.manifest"))?;

            let expected_hosts = Self::unique_names(
                config.supported_hosts().iter().map(ToString::to_string),
                "supported-hosts",
            )?;
            Self::validate_map_keys(
                lock.hosts.keys().cloned(),
                expected_hosts.iter().cloned(),
                &format!("{path}.hosts"),
            )?;
            let required_host_components =
                Self::required_host_components(toolchain_config.components());
            for (host, host_lock) in &lock.hosts {
                let canonical_host = Self::canonical_host(host, &format!("{path}.hosts"))?;
                Self::validate_component_set(
                    host_lock,
                    &required_host_components,
                    &format!("{path}.hosts.{canonical_host}.components"),
                )?;
            }

            let required_targets = target_sets.get(toolchain_id).cloned().unwrap_or_default();
            Self::validate_map_keys(
                lock.targets.keys().cloned(),
                required_targets.iter().cloned(),
                &format!("{path}.targets"),
            )?;
            for (target, target_lock) in &lock.targets {
                let canonical_target = Self::canonical_target(target, &format!("{path}.targets"))?;
                Self::validate_component_set(
                    target_lock,
                    &BTreeSet::from(["rust-std".to_owned()]),
                    &format!("{path}.targets.{canonical_target}.components"),
                )?;
            }
        }
        Ok(())
    }

    fn validate_toolchain_version(
        track: ToolchainTrack,
        lock: &ToolchainLock,
        path: &str,
    ) -> Result<(), LockError> {
        let valid = match track {
            ToolchainTrack::Stable => Self::is_stable_version(&lock.version),
            ToolchainTrack::Nightly => Self::is_nightly_version(&lock.version),
        };
        if !valid {
            return Err(LockError::invalid(
                format!("{path}.version"),
                format!(
                    "version `{}` does not match the {track:?} track",
                    lock.version
                ),
            ));
        }
        let compiler_version = SemverVersion::from_str(&lock.compiler_version)
            .map_err(|reason| LockError::invalid(format!("{path}.compilerVersion"), reason))?;
        if track == ToolchainTrack::Stable && !compiler_version.version().pre.is_empty() {
            return Err(LockError::invalid(
                format!("{path}.compilerVersion"),
                "stable toolchains cannot use a prerelease compiler version",
            ));
        }
        if track == ToolchainTrack::Nightly && compiler_version.version().pre.is_empty() {
            return Err(LockError::invalid(
                format!("{path}.compilerVersion"),
                "nightly toolchains must use a prerelease compiler version",
            ));
        }
        if track == ToolchainTrack::Stable && lock.version != lock.compiler_version {
            return Err(LockError::invalid(
                format!("{path}.compilerVersion"),
                "stable compiler version must match the locked release version",
            ));
        }
        Ok(())
    }

    fn is_stable_version(value: &str) -> bool {
        SemverVersion::from_str(value)
            .map(|version| version.version().pre.is_empty())
            .unwrap_or(false)
    }

    fn is_nightly_version(value: &str) -> bool {
        let Some(date) = value.strip_prefix("nightly-") else {
            return false;
        };
        Self::is_calendar_date(date)
    }

    fn is_calendar_date(value: &str) -> bool {
        value.len() == 10
            && value.as_bytes()[4] == b'-'
            && value.as_bytes()[7] == b'-'
            && value
                .bytes()
                .enumerate()
                .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
            && Self::has_valid_day(value)
    }

    fn has_valid_day(value: &str) -> bool {
        let year = value[0..4].parse::<u32>().expect("date year is numeric");
        let month = value[5..7].parse::<u32>().expect("date month is numeric");
        let day = value[8..10].parse::<u32>().expect("date day is numeric");
        let days_in_month = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
            2 => 28,
            _ => 0,
        };
        day > 0 && day <= days_in_month
    }

    fn required_host_components(configured: &[ToolchainComponent]) -> BTreeSet<String> {
        let mut components = BTreeSet::from([
            "cargo".to_owned(),
            "rust-std".to_owned(),
            "rustc".to_owned(),
        ]);
        components.extend(configured.iter().map(|component| {
            match component {
                ToolchainComponent::Clippy => "clippy",
                ToolchainComponent::Miri => "miri",
                ToolchainComponent::RustSrc => "rust-src",
                ToolchainComponent::Rustfmt => "rustfmt",
            }
            .to_owned()
        }));
        components
    }

    fn required_targets(config: &Config) -> BTreeMap<ToolchainId, BTreeSet<String>> {
        let mut targets = BTreeMap::new();
        for profile in config.profiles().values() {
            for toolchain in profile.toolchains() {
                targets
                    .entry(toolchain.clone())
                    .or_insert_with(BTreeSet::new)
                    .extend(profile.rust_targets().iter().map(ToString::to_string));
            }
        }
        targets
    }

    fn validate_component_set(
        component_set: &ToolchainHostLock,
        expected: &BTreeSet<String>,
        path: &str,
    ) -> Result<(), LockError> {
        Self::validate_map_keys(
            component_set.components.keys().cloned(),
            expected.iter().cloned(),
            path,
        )?;
        for (name, component) in &component_set.components {
            Self::validate_distribution_component(component, &format!("{path}.{name}"))?;
        }
        Ok(())
    }

    fn validate_distribution_component(
        component: &LockedComponent,
        path: &str,
    ) -> Result<(), LockError> {
        let value = &component.url;
        if !value.starts_with("https://static.rust-lang.org/dist/")
            || value.bytes().any(|byte| {
                byte.is_ascii_whitespace()
                    || byte.is_ascii_control()
                    || matches!(byte, b'%' | b'\\' | b'?' | b'#' | b'@')
            })
        {
            return Err(LockError::invalid(
                format!("{path}.url"),
                "Rust distribution URL must be a canonical static.rust-lang.org URL under /dist/",
            ));
        }
        let path_segments = value
            .strip_prefix("https://static.rust-lang.org/dist/")
            .unwrap_or_default()
            .split('/');
        if path_segments
            .clone()
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        {
            return Err(LockError::invalid(
                format!("{path}.url"),
                "Rust distribution URL contains an unsafe or empty path segment",
            ));
        }
        Ok(())
    }

    fn validate_url(value: &str, path: &str) -> Result<(), LockError> {
        let authority = value
            .strip_prefix("https://")
            .and_then(|remainder| remainder.split('/').next())
            .unwrap_or_default();
        let valid_authority = !authority.is_empty()
            && authority.bytes().any(|byte| byte.is_ascii_alphanumeric())
            && authority.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':' | b'[' | b']')
            });
        if !valid_authority
            || value
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        {
            return Err(LockError::invalid(
                path,
                "artifact URL must be an absolute HTTPS URL with a host",
            ));
        }
        Ok(())
    }

    fn validate_tools(input: &LockValidationInput<'_>, config: &Config) -> Result<(), LockError> {
        Self::validate_map_keys(
            input.tools.keys().map(ToString::to_string),
            config.tools().keys().map(ToString::to_string),
            "tools",
        )?;
        for (tool_id, tool_config) in config.tools() {
            let lock = &input.tools[tool_id];
            let path = format!("tools.{tool_id}");
            Self::validate_tool_metadata(tool_config, lock, &path)?;
            let expected_targets = tool_config
                .targets()
                .iter()
                .map(ToString::to_string)
                .collect::<BTreeSet<_>>();
            Self::validate_map_keys(
                lock.artifacts.keys().cloned(),
                expected_targets.iter().cloned(),
                &format!("{path}.artifacts"),
            )?;
            for (target, artifact) in &lock.artifacts {
                Self::validate_artifact_target(target, &expected_targets, &path)?;
                Self::validate_artifact(
                    tool_id,
                    tool_config,
                    &lock.version,
                    artifact,
                    &format!("{path}.artifacts.{target}"),
                )?;
            }
        }
        Ok(())
    }

    fn validate_tool_metadata(
        tool_config: &ToolConfig,
        lock: &ToolLock,
        path: &str,
    ) -> Result<(), LockError> {
        if lock.provider != tool_config.kind() {
            return Err(LockError::invalid(
                format!("{path}.provider"),
                format!(
                    "expected {:?}, found {:?}",
                    tool_config.kind(),
                    lock.provider
                ),
            ));
        }
        if let VersionPolicy::Exact(expected) = tool_config.version() {
            if &lock.version != expected {
                return Err(LockError::invalid(
                    format!("{path}.version"),
                    format!("expected {expected}, found {}", lock.version),
                ));
            }
        } else if !lock.version.version().pre.is_empty() {
            return Err(LockError::invalid(
                format!("{path}.version"),
                "latest-stable policy cannot lock a prerelease version",
            ));
        }

        let expected_crate = tool_config.crate_name();
        if lock.crate_name.as_deref() != expected_crate {
            return Err(LockError::invalid(
                format!("{path}.crate"),
                format!("expected {expected_crate:?}, found {:?}", lock.crate_name),
            ));
        }
        if tool_config.kind() == ToolKind::CargoPrebuilt && lock.crate_checksum.is_none() {
            return Err(LockError::invalid(
                format!("{path}.crateChecksum"),
                "a crates.io checksum is required for every cargo-prebuilt tool",
            ));
        }
        if tool_config.kind() != ToolKind::CargoPrebuilt && lock.crate_checksum.is_some() {
            return Err(LockError::invalid(
                format!("{path}.crateChecksum"),
                "crate checksums are only valid for cargo-prebuilt tools",
            ));
        }
        let expected_repository = tool_config.repository();
        if lock.repository.as_deref() != expected_repository {
            return Err(LockError::invalid(
                format!("{path}.repository"),
                format!(
                    "expected {expected_repository:?}, found {:?}",
                    lock.repository
                ),
            ));
        }
        let release_tag_required = tool_config.kind() == ToolKind::GithubRelease;
        if release_tag_required != lock.release_tag.is_some()
            || lock.release_tag.as_deref().is_some_and(str::is_empty)
        {
            return Err(LockError::invalid(
                format!("{path}.releaseTag"),
                "GitHub release locks require a non-empty release tag, other providers must omit it",
            ));
        }
        Ok(())
    }

    fn validate_artifact_target(
        target: &str,
        expected: &BTreeSet<String>,
        path: &str,
    ) -> Result<(), LockError> {
        let artifact_target = ArtifactTriple::from_str(target).map_err(|error| {
            LockError::invalid(format!("{path}.artifacts.{target}"), error.to_string())
        })?;
        if artifact_target.to_string() != target || !expected.contains(target) {
            return Err(LockError::invalid(
                format!("{path}.artifacts.{target}"),
                "artifact key must be a configured canonical target triple",
            ));
        }
        Ok(())
    }

    fn validate_artifact(
        tool_id: &ToolId,
        tool_config: &ToolConfig,
        version: &SemverVersion,
        artifact: &ToolArtifactLock,
        path: &str,
    ) -> Result<(), LockError> {
        if &artifact.version != version {
            return Err(LockError::invalid(
                format!("{path}.version"),
                format!(
                    "artifact version {} differs from tool version {version}",
                    artifact.version
                ),
            ));
        }
        Self::validate_url(&artifact.url, &format!("{path}.url"))?;
        let expected_commands = tool_config
            .commands()
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        if artifact.format == ArchiveFormat::Raw && expected_commands.len() > 1 {
            return Err(LockError::invalid(
                format!("{path}.format"),
                "raw artifacts can only provide one command",
            ));
        }
        let actual_commands = artifact.binaries.keys().cloned().collect::<BTreeSet<_>>();
        if expected_commands != actual_commands {
            return Err(LockError::invalid(
                format!("{path}.binaries"),
                format!("expected commands {expected_commands:?}, found {actual_commands:?}"),
            ));
        }
        Self::validate_resolution(tool_id, tool_config, artifact.resolution, path)
    }

    fn validate_resolution(
        tool_id: &ToolId,
        tool_config: &ToolConfig,
        resolution: ResolutionSource,
        path: &str,
    ) -> Result<(), LockError> {
        let allowed = match tool_config.kind() {
            ToolKind::GithubRelease => resolution == ResolutionSource::GithubRelease,
            ToolKind::RustupDist => resolution == ResolutionSource::RustupDist,
            ToolKind::CargoPrebuilt => match resolution {
                ResolutionSource::CrateMetadata => {
                    tool_config.strategies().is_some_and(|strategies| {
                        strategies.contains(&ResolutionStrategy::CrateMetadata)
                    })
                }
                ResolutionSource::QuickInstall => {
                    tool_config.strategies().is_some_and(|strategies| {
                        strategies.contains(&ResolutionStrategy::QuickInstall)
                    })
                }
                ResolutionSource::CustomOverride => tool_config.binstall().is_some(),
                ResolutionSource::GithubRelease
                | ResolutionSource::RustupDist
                | ResolutionSource::RustDist => false,
            },
        };
        if allowed {
            Ok(())
        } else {
            Err(LockError::invalid(
                format!("{path}.resolution"),
                format!("resolution {resolution:?} is not allowed for tool `{tool_id}`"),
            ))
        }
    }

    fn canonical_host(value: &str, path: &str) -> Result<String, LockError> {
        let host = HostTriple::from_str(value)
            .map_err(|error| LockError::invalid(path, error.to_string()))?;
        if host.to_string() != value {
            return Err(LockError::invalid(
                path,
                format!("host `{value}` is not canonical"),
            ));
        }
        Ok(value.to_owned())
    }

    fn canonical_target(value: &str, path: &str) -> Result<String, LockError> {
        let target = TargetTriple::from_str(value)
            .map_err(|error| LockError::invalid(path, error.to_string()))?;
        if target.to_string() != value {
            return Err(LockError::invalid(
                path,
                format!("target `{value}` is not canonical"),
            ));
        }
        Ok(value.to_owned())
    }

    fn unique_names(
        values: impl Iterator<Item = String>,
        path: &str,
    ) -> Result<BTreeSet<String>, LockError> {
        let mut names = BTreeSet::new();
        for value in values {
            if !names.insert(value.clone()) {
                return Err(LockError::invalid(
                    path,
                    format!("duplicate entry `{value}`"),
                ));
            }
        }
        Ok(names)
    }

    fn validate_map_keys(
        actual: impl Iterator<Item = String>,
        expected: impl Iterator<Item = String>,
        path: &str,
    ) -> Result<(), LockError> {
        let actual = Self::unique_names(actual, path)?;
        let expected = Self::unique_names(expected, path)?;
        if actual != expected {
            return Err(LockError::invalid(
                path,
                format!("expected keys {expected:?}, found {actual:?}"),
            ));
        }
        Ok(())
    }
}
