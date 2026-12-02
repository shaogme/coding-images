use std::{
    collections::BTreeMap,
    fmt::{Display, Formatter, Result as FmtResult},
    str::FromStr,
};

use serde::{Deserialize, Deserializer, Serialize, de::Error as SerdeDeError};
use thiserror::Error;

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum IdentifierError {
    #[error("{kind} identifier cannot be empty")]
    Empty { kind: &'static str },
    #[error(
        "{kind} identifier `{value}` must start with a lowercase ASCII letter or digit and contain only lowercase ASCII letters, digits, `_`, or `-`"
    )]
    InvalidFormat { kind: &'static str, value: String },
}

fn validate_identifier(value: &str, kind: &'static str) -> Result<(), IdentifierError> {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return Err(IdentifierError::Empty { kind });
    };
    let starts_with_valid_character = first.is_ascii_lowercase() || first.is_ascii_digit();
    let contains_only_valid_characters = value.chars().all(|character| {
        character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || character == '-'
            || character == '_'
    });

    if starts_with_valid_character && contains_only_valid_characters {
        Ok(())
    } else {
        Err(IdentifierError::InvalidFormat {
            kind,
            value: value.to_owned(),
        })
    }
}

macro_rules! define_identifier {
    ($identifier:ident, $kind:literal) => {
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
        #[serde(transparent)]
        pub struct $identifier(String);

        impl $identifier {
            pub fn new(value: impl Into<String>) -> Result<Self, IdentifierError> {
                let value = value.into();
                validate_identifier(&value, $kind)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Display for $identifier {
            fn fmt(&self, formatter: &mut Formatter<'_>) -> FmtResult {
                formatter.write_str(&self.0)
            }
        }

        impl FromStr for $identifier {
            type Err = IdentifierError;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Self::new(value)
            }
        }

        impl<'de> Deserialize<'de> for $identifier {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let value = String::deserialize(deserializer)?;
                Self::new(value).map_err(D::Error::custom)
            }
        }
    };
}

define_identifier!(ToolId, "tool");
define_identifier!(CommandId, "command");
define_identifier!(ToolchainId, "toolchain");
define_identifier!(ProfileId, "profile");

#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[error(
    "command `{command}` is already claimed by tool `{existing_owner}` and cannot also belong to `{requested_owner}`"
)]
pub struct CommandConflictError {
    command: CommandId,
    existing_owner: ToolId,
    requested_owner: ToolId,
}

impl CommandConflictError {
    fn new(command: CommandId, existing_owner: ToolId, requested_owner: ToolId) -> Self {
        Self {
            command,
            existing_owner,
            requested_owner,
        }
    }

    pub fn command(&self) -> &CommandId {
        &self.command
    }

    pub fn existing_owner(&self) -> &ToolId {
        &self.existing_owner
    }

    pub fn requested_owner(&self) -> &ToolId {
        &self.requested_owner
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandRegistry {
    owners: BTreeMap<CommandId, ToolId>,
}

impl CommandRegistry {
    pub fn claim(&mut self, command: CommandId, owner: ToolId) -> Result<(), CommandConflictError> {
        if let Some(existing_owner) = self.owners.get(&command) {
            return Err(CommandConflictError::new(
                command,
                existing_owner.clone(),
                owner,
            ));
        }
        self.owners.insert(command, owner);
        Ok(())
    }

    pub fn owner(&self, command: &CommandId) -> Option<&ToolId> {
        self.owners.get(command)
    }

    pub fn len(&self) -> usize {
        self.owners.len()
    }

    pub fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }
}
