// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;

use regex::{Regex, RegexBuilder};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::value::ValueNotFound;
use crate::{IdentityField, Value, Values};

#[derive(Clone, Debug)]
pub struct Pattern {
    source: String,
    regex: Regex,
    groups: Vec<(String, IdentityField)>,
}

impl Pattern {
    /// # Errors
    ///
    /// Fails when `source` is not a regular expression, or has a group name that is not an identity field.
    pub fn new(source: &str) -> Result<Pattern, PatternError> {
        let blank = Value::ALL.iter().fold(source.to_owned(), |text, value| {
            text.replace(value.placeholder(), "")
        });
        Pattern::compile(source, &blank)
    }

    /// # Errors
    ///
    /// Fails for a placeholder of a value that no step found yet, or when the filled pattern does not compile.
    pub fn fill(&self, values: &Values) -> Result<Pattern, FillError> {
        let filled = values.fill(&self.source, regex::escape)?;
        Ok(Pattern::compile(&self.source, &filled)?)
    }

    fn compile(source: &str, expression: &str) -> Result<Pattern, PatternError> {
        let regex = RegexBuilder::new(expression)
            .multi_line(true)
            .build()
            .map_err(|error| PatternError::Regex {
                pattern: source.to_owned(),
                error,
            })?;
        let groups = regex
            .capture_names()
            .flatten()
            .map(|name| match name.parse() {
                Ok(field) => Ok((name.to_owned(), field)),
                Err(_) => Err(PatternError::Group {
                    pattern: source.to_owned(),
                    group: name.to_owned(),
                }),
            })
            .collect::<Result<_, _>>()?;
        Ok(Pattern {
            source: source.to_owned(),
            regex,
            groups,
        })
    }

    #[must_use]
    pub fn find<'t>(&self, text: &'t str) -> Option<Vec<(IdentityField, &'t str)>> {
        let captures = self.regex.captures(text)?;
        let shown = |name: &str| captures.name(name).map_or("", |group| group.as_str());
        Some(
            self.groups
                .iter()
                .map(|(name, field)| (*field, shown(name)))
                .collect(),
        )
    }
}

#[derive(Debug)]
pub enum PatternError {
    Regex {
        pattern: String,
        error: regex::Error,
    },
    Group {
        pattern: String,
        group: String,
    },
}

impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PatternError::Regex { pattern, .. } => write!(f, "{pattern:?} is not a pattern"),
            PatternError::Group { pattern, group } => {
                write!(
                    f,
                    "the group {group} of {pattern:?} is not an identity field"
                )
            }
        }
    }
}

impl Error for PatternError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            PatternError::Regex { error, .. } => Some(error),
            PatternError::Group { .. } => None,
        }
    }
}

#[derive(Debug)]
pub enum FillError {
    Unfound(ValueNotFound),
    Pattern(PatternError),
}

impl From<ValueNotFound> for FillError {
    fn from(unfound: ValueNotFound) -> FillError {
        FillError::Unfound(unfound)
    }
}

impl From<PatternError> for FillError {
    fn from(error: PatternError) -> FillError {
        FillError::Pattern(error)
    }
}

impl fmt::Display for FillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FillError::Unfound(unfound) => unfound.fmt(f),
            FillError::Pattern(error) => error.fmt(f),
        }
    }
}

impl Error for FillError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            FillError::Unfound(unfound) => unfound.source(),
            FillError::Pattern(error) => error.source(),
        }
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.regex.as_str())
    }
}

impl Serialize for Pattern {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.source)
    }
}

impl<'de> Deserialize<'de> for Pattern {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Pattern, D::Error> {
        Pattern::new(&String::deserialize(deserializer)?)
            .map_err(|error| D::Error::custom(ftlproxy_causes::causes(&error)))
    }
}
