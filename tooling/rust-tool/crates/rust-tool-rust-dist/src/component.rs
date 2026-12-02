use std::io::{Cursor, Read};

use hex::encode;
use rust_tool_model::{HostTriple, Sha256Digest, TargetTriple, ToolchainComponent};
use sha2::{Digest, Sha256};

use crate::RustDistError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RustDistArchiveFormat {
    TarZst,
    TarXz,
    TarGz,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComponentArtifact {
    package: String,
    target: String,
    url: String,
    format: RustDistArchiveFormat,
    sha256: Sha256Digest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockedDistArtifact {
    package: String,
    target: String,
    url: String,
    sha256: Sha256Digest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetComponentGroup {
    target: TargetTriple,
    components: Vec<ComponentArtifact>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RustDistPlan {
    manifest_date: String,
    compiler_version: String,
    host: HostTriple,
    host_components: Vec<ComponentArtifact>,
    target_components: Vec<TargetComponentGroup>,
}

pub(crate) struct ComponentSelector;

impl ComponentArtifact {
    pub(crate) fn new(
        package: impl Into<String>,
        target: impl Into<String>,
        url: impl Into<String>,
        format: RustDistArchiveFormat,
        sha256: Sha256Digest,
    ) -> Self {
        Self {
            package: package.into(),
            target: target.into(),
            url: url.into(),
            format,
            sha256,
        }
    }

    pub fn package(&self) -> &str {
        &self.package
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn format(&self) -> RustDistArchiveFormat {
        self.format
    }

    pub fn sha256(&self) -> &Sha256Digest {
        &self.sha256
    }

    pub fn verify_contents(&self, contents: &[u8]) -> Result<(), RustDistError> {
        self.verify_reader(Cursor::new(contents))
    }

    pub fn verify_reader<Reader>(&self, mut reader: Reader) -> Result<(), RustDistError>
    where
        Reader: Read,
    {
        let mut digest = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let bytes_read =
                reader
                    .read(&mut buffer)
                    .map_err(|error| RustDistError::ChecksumReadFailure {
                        package: self.package.clone(),
                        target: self.target.clone(),
                        reason: error.to_string(),
                    })?;
            if bytes_read == 0 {
                break;
            }
            digest.update(&buffer[..bytes_read]);
        }
        let actual = encode(digest.finalize());
        if actual == self.sha256.as_str() {
            return Ok(());
        }
        Err(RustDistError::ChecksumMismatch {
            package: self.package.clone(),
            target: self.target.clone(),
            expected: self.sha256.to_string(),
            actual,
        })
    }
}

impl LockedDistArtifact {
    pub fn new(
        package: impl Into<String>,
        target: impl Into<String>,
        url: impl Into<String>,
        sha256: Sha256Digest,
    ) -> Self {
        Self {
            package: package.into(),
            target: target.into(),
            url: url.into(),
            sha256,
        }
    }

    pub fn package(&self) -> &str {
        &self.package
    }

    pub fn target(&self) -> &str {
        &self.target
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn sha256(&self) -> &Sha256Digest {
        &self.sha256
    }
}

impl TargetComponentGroup {
    pub(crate) fn new(target: TargetTriple, components: Vec<ComponentArtifact>) -> Self {
        Self { target, components }
    }

    pub fn target(&self) -> &TargetTriple {
        &self.target
    }

    pub fn components(&self) -> &[ComponentArtifact] {
        &self.components
    }
}

impl RustDistPlan {
    pub(crate) fn new(
        manifest_date: impl Into<String>,
        compiler_version: impl Into<String>,
        host: HostTriple,
        host_components: Vec<ComponentArtifact>,
        target_components: Vec<TargetComponentGroup>,
    ) -> Self {
        Self {
            manifest_date: manifest_date.into(),
            compiler_version: compiler_version.into(),
            host,
            host_components,
            target_components,
        }
    }

    pub fn manifest_date(&self) -> &str {
        &self.manifest_date
    }

    pub fn compiler_version(&self) -> &str {
        &self.compiler_version
    }

    pub fn host(&self) -> &HostTriple {
        &self.host
    }

    pub fn host_components(&self) -> &[ComponentArtifact] {
        &self.host_components
    }

    pub fn target_components(&self) -> &[TargetComponentGroup] {
        &self.target_components
    }
}

impl ComponentSelector {
    pub(crate) fn package_name(component: ToolchainComponent) -> &'static str {
        match component {
            ToolchainComponent::Rustc => "rustc",
            ToolchainComponent::Cargo => "cargo",
            ToolchainComponent::RustStd => "rust-std",
            ToolchainComponent::Clippy => "clippy-preview",
            ToolchainComponent::Miri => "miri-preview",
            ToolchainComponent::RustSrc => "rust-src",
            ToolchainComponent::Rustfmt => "rustfmt-preview",
        }
    }
}
