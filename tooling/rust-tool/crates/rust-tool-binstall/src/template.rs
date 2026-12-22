use std::{iter::Peekable, mem, str::Chars};

use cfg_expr::{
    Expression, Predicate, TargetPredicate,
    expr::TargetMatcher,
    targets::{TargetInfo, get_builtin_target_by_triple},
};
use rust_tool_model::{ArtifactTriple, SemverVersion};
use semver::Version;
use target_lexicon::OperatingSystem;

use crate::{
    BinstallError,
    candidates::{GithubRelease, PackageFormat},
    manifest::CrateManifest,
};

#[derive(Clone, Debug, Eq, PartialEq)]
enum TemplatePart {
    Literal(String),
    Variable(String),
}

pub(crate) struct TemplateContext<'a> {
    package: &'a CrateManifest,
    target: &'a ArtifactTriple,
    format: PackageFormat,
    binary: Option<&'a str>,
    architecture_alias: Option<&'a str>,
}

impl<'a> TemplateContext<'a> {
    pub(crate) fn new(
        package: &'a CrateManifest,
        target: &'a ArtifactTriple,
        format: PackageFormat,
        binary: Option<&'a str>,
        architecture_alias: Option<&'a str>,
    ) -> Self {
        Self {
            package,
            target,
            format,
            binary,
            architecture_alias,
        }
    }

    fn value(&self, name: &str) -> Result<String, BinstallError> {
        let target = self.target.target().triple();
        match name {
            "name" => Ok(self.package.name().to_owned()),
            "version" => Ok(self.package.version().to_string()),
            "repo" => self.repository_values().map(|(root, _)| root),
            "subcrate" => self
                .repository_values()?
                .1
                .ok_or_else(|| self.missing_value(name)),
            "bin" => self
                .binary
                .map(str::to_owned)
                .ok_or_else(|| self.missing_value(name)),
            "target" => Ok(self.target.to_string()),
            "archive-suffix" => Ok(self.format.suffix().to_owned()),
            "archive-format" => Ok(self.format.name().to_owned()),
            "binary-ext" => Ok(self.binary_extension()),
            "target-family" => Ok(self.target_family()),
            "os-name" => Ok(self.os_name()),
            "target-arch" => Ok(self
                .architecture_alias
                .map(str::to_owned)
                .unwrap_or_else(|| target.architecture.into_str().into_owned())),
            "target-libc" => Ok(target.environment.into_str().into_owned()),
            "target-vendor" => Ok(target.vendor.as_str().to_owned()),
            _ => Err(BinstallError::UnknownTemplateVariable {
                name: name.to_owned(),
            }),
        }
    }

    fn missing_value(&self, name: &str) -> BinstallError {
        BinstallError::MissingTemplateValue {
            name: name.to_owned(),
            crate_name: self.package.name().to_owned(),
        }
    }

    fn repository_values(&self) -> Result<(String, Option<String>), BinstallError> {
        self.package
            .repository()
            .map(GithubRelease::template_repository)
            .ok_or_else(|| self.missing_value("repo"))
    }

    fn binary_extension(&self) -> String {
        if self.target.target().operating_system() == OperatingSystem::Windows {
            ".exe".to_owned()
        } else {
            String::new()
        }
    }

    fn target_info(&self) -> Option<&'static TargetInfo> {
        let target = self.target.to_string();
        get_builtin_target_by_triple(&target)
    }

    fn target_family(&self) -> String {
        self.target
            .target()
            .operating_system()
            .into_str()
            .into_owned()
    }

    fn os_name(&self) -> String {
        self.target_info()
            .and_then(|info| info.os.as_ref())
            .map(|os| os.as_str().to_owned())
            .unwrap_or_else(|| {
                self.target
                    .target()
                    .triple()
                    .operating_system
                    .into_str()
                    .into_owned()
            })
    }
}

pub(crate) struct TemplateRenderer;

impl TemplateContext<'_> {
    pub(crate) fn repository_has_subcrate(package: &CrateManifest) -> bool {
        package
            .repository()
            .map(GithubRelease::template_repository)
            .and_then(|(_, subcrate)| subcrate)
            .is_some()
    }
}

impl TemplateRenderer {
    pub(crate) fn render(
        template: &str,
        context: &TemplateContext<'_>,
    ) -> Result<String, BinstallError> {
        let parts = Self::parse(template)?;
        let mut rendered = String::new();
        for part in parts {
            match part {
                TemplatePart::Literal(value) => rendered.push_str(&value),
                TemplatePart::Variable(name) => rendered.push_str(&context.value(&name)?),
            }
        }
        Ok(rendered)
    }

    pub(crate) fn uses_variable(template: &str, variable: &str) -> Result<bool, BinstallError> {
        Ok(Self::parse(template)?
            .iter()
            .any(|part| matches!(part, TemplatePart::Variable(name) if name == variable)))
    }

    pub(crate) fn architecture_aliases(
        target: &ArtifactTriple,
        templates: &[&str],
    ) -> Result<Vec<Option<String>>, BinstallError> {
        let has_architecture_variable = templates.iter().try_fold(false, |found, template| {
            Ok::<bool, BinstallError>(found || Self::uses_variable(template, "target-arch")?)
        })?;
        if !has_architecture_variable {
            return Ok(vec![None]);
        }
        let architecture = target.target().triple().architecture.into_str();
        let alias = match architecture.as_ref() {
            "aarch64" => Some("arm64"),
            "x86_64" => Some("amd64"),
            _ => None,
        };
        let mut aliases = vec![None];
        if let Some(alias) = alias {
            aliases.push(Some(alias.to_owned()));
        }
        Ok(aliases)
    }

    pub(crate) fn cfg_matches(
        expression: &str,
        target: &ArtifactTriple,
        metadata_version: &SemverVersion,
    ) -> Result<bool, BinstallError> {
        let expression = Self::cfg_expression(expression)?;
        let has_target_predicates = expression
            .predicates()
            .any(|predicate| matches!(predicate, Predicate::Target(_)));
        let target_info = has_target_predicates
            .then(|| Self::cfg_target_info(expression.original(), target))
            .transpose()?;
        let version_thresholds = expression
            .predicates()
            .filter_map(|predicate| match predicate {
                Predicate::KeyValue {
                    key: "binstall_version_at_least",
                    val,
                } => Some(Self::parse_binstall_version_threshold(
                    expression.original(),
                    val,
                )),
                _ => None,
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut version_thresholds = version_thresholds.into_iter();
        Ok(expression.eval(|predicate| match predicate {
            Predicate::Target(predicate) => target_info.is_some_and(|info| info.matches(predicate)),
            Predicate::KeyValue {
                key: "binstall_version_at_least",
                ..
            } => version_thresholds
                .next()
                .is_some_and(|threshold| metadata_version.version() >= &threshold),
            _ => false,
        }))
    }

    pub(crate) fn validate_cfg(expression: &str) -> Result<(), BinstallError> {
        let parsed = Self::cfg_expression(expression)?;
        for predicate in parsed.predicates() {
            match predicate {
                Predicate::Target(
                    TargetPredicate::Arch(_)
                    | TargetPredicate::Env(_)
                    | TargetPredicate::Family(_)
                    | TargetPredicate::Os(_)
                    | TargetPredicate::Vendor(_),
                ) => {}
                Predicate::KeyValue {
                    key: "binstall_version_at_least",
                    val,
                } => {
                    Self::parse_binstall_version_threshold(expression, val)?;
                }
                unsupported => {
                    return Err(BinstallError::InvalidCfg {
                        expression: expression.to_owned(),
                        reason: format!(
                            "unsupported cfg predicate `{unsupported:?}`; supported predicates are target_os, target_arch, target_env, target_vendor, target_family, and binstall_version_at_least"
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    fn parse_binstall_version_threshold(
        expression: &str,
        value: &str,
    ) -> Result<Version, BinstallError> {
        let components = value.split('.').collect::<Vec<_>>();
        if !matches!(components.len(), 2 | 3)
            || components.iter().any(|component| {
                component.is_empty() || !component.bytes().all(|b| b.is_ascii_digit())
            })
        {
            return Err(BinstallError::InvalidCfg {
                expression: expression.to_owned(),
                reason: format!(
                    "binstall_version_at_least threshold `{value}` must contain numeric major.minor or major.minor.patch components"
                ),
            });
        }
        let normalized = if components.len() == 2 {
            format!("{value}.0")
        } else {
            value.to_owned()
        };
        Version::parse(&normalized).map_err(|error| BinstallError::InvalidCfg {
            expression: expression.to_owned(),
            reason: format!("invalid binstall_version_at_least threshold `{value}`: {error}"),
        })
    }

    fn cfg_target_info(
        expression: &str,
        target: &ArtifactTriple,
    ) -> Result<&'static TargetInfo, BinstallError> {
        let target_name = target.to_string();
        get_builtin_target_by_triple(&target_name).ok_or_else(|| BinstallError::UnknownCfgTarget {
            target: format!("{target_name} in `{expression}`"),
        })
    }

    fn cfg_expression(expression: &str) -> Result<Expression, BinstallError> {
        let inner = expression
            .strip_prefix("cfg(")
            .and_then(|value| value.strip_suffix(')'))
            .ok_or_else(|| BinstallError::InvalidCfg {
                expression: expression.to_owned(),
                reason: "cfg expression must use the `cfg(...)` form".to_owned(),
            })?;
        Expression::parse(inner).map_err(|error| BinstallError::InvalidCfg {
            expression: expression.to_owned(),
            reason: error.to_string(),
        })
    }

    fn parse(template: &str) -> Result<Vec<TemplatePart>, BinstallError> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut characters = template.chars().peekable();
        while let Some(character) = characters.next() {
            match character {
                '\\' => Self::push_escape(&mut characters, &mut literal),
                '{' => {
                    if !literal.is_empty() {
                        parts.push(TemplatePart::Literal(mem::take(&mut literal)));
                    }
                    let mut variable = String::new();
                    let mut closed = false;
                    for next in characters.by_ref() {
                        if next == '}' {
                            closed = true;
                            break;
                        }
                        variable.push(next);
                    }
                    if !closed {
                        return Err(BinstallError::InvalidTemplate {
                            template: template.to_owned(),
                            reason: "unclosed variable".to_owned(),
                        });
                    }
                    let variable = variable.trim().to_owned();
                    if variable.is_empty() {
                        return Err(BinstallError::InvalidTemplate {
                            template: template.to_owned(),
                            reason: "empty variable".to_owned(),
                        });
                    }
                    parts.push(TemplatePart::Variable(variable));
                }
                '}' => {
                    return Err(BinstallError::InvalidTemplate {
                        template: template.to_owned(),
                        reason: "unmatched closing brace".to_owned(),
                    });
                }
                _ => literal.push(character),
            }
        }
        if !literal.is_empty() {
            parts.push(TemplatePart::Literal(literal));
        }
        Ok(parts)
    }

    fn push_escape(characters: &mut Peekable<Chars<'_>>, literal: &mut String) {
        match characters.next() {
            Some('{') => literal.push('{'),
            Some('}') => literal.push('}'),
            Some('\\') => literal.push('\\'),
            Some(character) => {
                literal.push('\\');
                literal.push(character);
            }
            None => literal.push('\\'),
        }
    }
}
