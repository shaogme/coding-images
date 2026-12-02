pub use target_lexicon::{
    Architecture, BinaryFormat, Environment, OperatingSystem, Triple, Vendor,
};

use std::{
    fmt::{Display, Formatter, Result as FmtResult},
    str::FromStr,
};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as SerdeDeError};
use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Libc {
    Gnu,
    Musl,
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum TargetTripleError {
    #[error("invalid target triple `{value}`: {reason}")]
    Invalid { value: String, reason: String },
    #[error("libc override `{libc}` is only supported for Linux target `{target}`")]
    LibcOverrideOnNonLinux { target: String, libc: Libc },
    #[error("cannot map `{libc}` libc for target `{target}` while preserving its ABI")]
    UnsupportedLibcMapping { target: String, libc: Libc },
}

impl Display for Libc {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        match self {
            Self::Gnu => formatter.write_str("gnu"),
            Self::Musl => formatter.write_str("musl"),
        }
    }
}

impl Libc {
    fn from_environment(environment: Environment) -> Option<Self> {
        match environment {
            Environment::Gnu
            | Environment::Gnuabi64
            | Environment::Gnueabi
            | Environment::Gnueabihf
            | Environment::Gnuspe
            | Environment::Gnux32
            | Environment::GnuIlp32
            | Environment::GnuLlvm => Some(Self::Gnu),
            Environment::Musl
            | Environment::Musleabi
            | Environment::Musleabihf
            | Environment::Muslabi64 => Some(Self::Musl),
            _ => None,
        }
    }

    fn environment_for(self, current: Environment) -> Option<Environment> {
        match (current, self) {
            (Environment::Unknown, Self::Gnu) => Some(Environment::Gnu),
            (Environment::Unknown, Self::Musl) => Some(Environment::Musl),
            (Environment::Gnu, Self::Gnu) | (Environment::Musl, Self::Musl) => Some(current),
            (Environment::Gnueabi, Self::Gnu) | (Environment::Musleabi, Self::Musl) => {
                Some(current)
            }
            (Environment::Gnueabihf, Self::Gnu) | (Environment::Musleabihf, Self::Musl) => {
                Some(current)
            }
            (Environment::Gnuabi64, Self::Gnu) | (Environment::Muslabi64, Self::Musl) => {
                Some(current)
            }
            (Environment::Gnu, Self::Musl) => Some(Environment::Musl),
            (Environment::Musl, Self::Gnu) => Some(Environment::Gnu),
            (Environment::Gnueabi, Self::Musl) => Some(Environment::Musleabi),
            (Environment::Musleabi, Self::Gnu) => Some(Environment::Gnueabi),
            (Environment::Gnueabihf, Self::Musl) => Some(Environment::Musleabihf),
            (Environment::Musleabihf, Self::Gnu) => Some(Environment::Gnueabihf),
            (Environment::Gnuabi64, Self::Musl) => Some(Environment::Muslabi64),
            (Environment::Muslabi64, Self::Gnu) => Some(Environment::Gnuabi64),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct TargetTriple {
    triple: Triple,
}

impl TargetTriple {
    fn new(triple: Triple) -> Self {
        Self { triple }
    }

    pub fn triple(&self) -> &Triple {
        &self.triple
    }

    pub fn architecture(&self) -> Architecture {
        self.triple.architecture
    }

    pub fn vendor(&self) -> Vendor {
        self.triple.vendor.clone()
    }

    pub fn operating_system(&self) -> OperatingSystem {
        self.triple.operating_system
    }

    pub fn environment(&self) -> Environment {
        self.triple.environment
    }

    pub fn libc(&self) -> Option<Libc> {
        if self.operating_system() == OperatingSystem::Linux {
            Libc::from_environment(self.environment())
        } else {
            None
        }
    }

    pub fn with_libc(&self, libc: Libc) -> Result<Self, TargetTripleError> {
        let target = self.to_string();
        if self.operating_system() != OperatingSystem::Linux {
            return Err(TargetTripleError::LibcOverrideOnNonLinux { target, libc });
        }

        let Some(environment) = libc.environment_for(self.environment()) else {
            return Err(TargetTripleError::UnsupportedLibcMapping { target, libc });
        };
        let mut triple = self.triple.clone();
        triple.environment = environment;
        Ok(Self::new(triple))
    }
}

impl Display for TargetTriple {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(formatter, "{}", self.triple)
    }
}

impl FromStr for TargetTriple {
    type Err = TargetTripleError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Triple::from_str(value)
            .map(Self::new)
            .map_err(|error| TargetTripleError::Invalid {
                value: value.to_owned(),
                reason: error.to_string(),
            })
    }
}

impl Serialize for TargetTriple {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for TargetTriple {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::from_str(&value).map_err(D::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ArtifactTriple(TargetTriple);

impl ArtifactTriple {
    pub fn new(target: TargetTriple) -> Self {
        Self(target)
    }

    pub fn target(&self) -> &TargetTriple {
        &self.0
    }
}

impl Display for ArtifactTriple {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(formatter, "{}", self.0)
    }
}

impl FromStr for ArtifactTriple {
    type Err = TargetTripleError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        TargetTriple::from_str(value).map(Self::new)
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HostTriple(TargetTriple);

impl HostTriple {
    pub fn new(target: TargetTriple) -> Self {
        Self(target)
    }

    pub fn target(&self) -> &TargetTriple {
        &self.0
    }

    pub fn artifact_triple(
        &self,
        libc_override: Option<Libc>,
    ) -> Result<ArtifactTriple, TargetTripleError> {
        let target = match libc_override {
            Some(libc) => self.0.with_libc(libc)?,
            None => self.0.clone(),
        };
        Ok(ArtifactTriple::new(target))
    }
}

impl Display for HostTriple {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
        write!(formatter, "{}", self.0)
    }
}

impl FromStr for HostTriple {
    type Err = TargetTripleError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        TargetTriple::from_str(value).map(Self::new)
    }
}
