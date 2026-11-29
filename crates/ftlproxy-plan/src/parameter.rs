// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};

use crate::Value;

static PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{(\w+)\}").expect("the placeholder pattern is valid"));

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Integer,
    Text,
}

impl Kind {
    fn admits(self, value: &str) -> bool {
        match self {
            Kind::Integer => value.parse::<i64>().is_ok(),
            Kind::Text => true,
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Integer => "an integer",
            Kind::Text => "text",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Argument {
    pub name: String,
    pub value: String,
}

impl FromStr for Argument {
    type Err = NoValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (name, value) = text
            .split_once('=')
            .ok_or_else(|| NoValue(text.to_owned()))?;
        Ok(Argument {
            name: name.to_owned(),
            value: value.to_owned(),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct NoValue(String);

impl fmt::Display for NoValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the argument {:?} does not contain `=<value>`", self.0)
    }
}

impl std::error::Error for NoValue {}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ArgumentError {
    Unknown(String),
    Twice(String),
    Missing(String),
    Kind {
        name: String,
        value: String,
        kind: Kind,
    },
    Reserved(String),
}

impl fmt::Display for ArgumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgumentError::Unknown(name) => {
                write!(f, "the plan does not declare the parameter {name}")
            }
            ArgumentError::Twice(name) => write!(f, "two arguments give the parameter {name}"),
            ArgumentError::Missing(name) => write!(f, "no argument gives the parameter {name}"),
            ArgumentError::Kind { name, value, kind } => {
                write!(f, "the parameter {name} needs {kind}, not {value:?}")
            }
            ArgumentError::Reserved(name) => {
                write!(
                    f,
                    "the parameter {name} has the name of a value that a step finds"
                )
            }
        }
    }
}

impl std::error::Error for ArgumentError {}

#[derive(Debug, Default, Deserialize)]
#[serde(transparent)]
pub(crate) struct Parameters(BTreeMap<String, Kind>);

impl Parameters {
    pub(crate) fn fill(
        &self,
        plan: toml::Table,
        arguments: &[Argument],
    ) -> Result<toml::Table, ArgumentError> {
        if let Some(name) = (self.0.keys()).find(|name| reserved(name)) {
            return Err(ArgumentError::Reserved(name.clone()));
        }
        let mut values = BTreeMap::new();
        for Argument { name, value } in arguments {
            let kind = *self
                .0
                .get(name)
                .ok_or_else(|| ArgumentError::Unknown(name.clone()))?;
            if !kind.admits(value) {
                return Err(ArgumentError::Kind {
                    name: name.clone(),
                    value: value.clone(),
                    kind,
                });
            }
            if values.insert(name.as_str(), value.as_str()).is_some() {
                return Err(ArgumentError::Twice(name.clone()));
            }
        }
        if let Some(name) = (self.0.keys()).find(|name| !values.contains_key(name.as_str())) {
            return Err(ArgumentError::Missing(name.clone()));
        }
        Ok(fill_table(plan, &values))
    }
}

fn reserved(name: &str) -> bool {
    let placeholder = format!("{{{name}}}");
    Value::ALL
        .iter()
        .any(|value| value.placeholder() == placeholder)
}

fn fill_table(table: toml::Table, values: &BTreeMap<&str, &str>) -> toml::Table {
    table
        .into_iter()
        .map(|(key, item)| (fill_text(&key, values), fill_item(item, values)))
        .collect()
}

fn fill_item(item: toml::Value, values: &BTreeMap<&str, &str>) -> toml::Value {
    match item {
        toml::Value::String(text) => toml::Value::String(fill_text(&text, values)),
        toml::Value::Array(items) => toml::Value::Array(
            items
                .into_iter()
                .map(|item| fill_item(item, values))
                .collect(),
        ),
        toml::Value::Table(table) => toml::Value::Table(fill_table(table, values)),
        other => other,
    }
}

fn fill_text(text: &str, values: &BTreeMap<&str, &str>) -> String {
    PLACEHOLDER
        .replace_all(text, |found: &Captures<'_>| {
            values
                .get(&found[1])
                .map_or_else(|| found[0].to_owned(), |value| (*value).to_owned())
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(given: &[&str]) -> Vec<Argument> {
        given.iter().map(|text| text.parse().unwrap()).collect()
    }

    fn parameters(declared: &[(&str, Kind)]) -> Parameters {
        Parameters(
            (declared.iter())
                .map(|(name, kind)| ((*name).to_owned(), *kind))
                .collect(),
        )
    }

    #[test]
    fn an_argument_is_a_name_and_a_value() {
        assert_eq!(
            "blend=a=b.blend".parse(),
            Ok(Argument {
                name: "blend".into(),
                value: "a=b.blend".into(),
            })
        );
        assert_eq!("width".parse::<Argument>(), Err(NoValue("width".into())));
    }

    #[test]
    fn placeholders_of_parameters_take_the_values_of_their_arguments() {
        let plan: toml::Table = toml::from_str(
            r#"
            command = ["render", "--width", "{width}", "{scene}", "{presented}", "{other}"]
            json = { "/{scene}/width" = "{width}" }
            "#,
        )
        .unwrap();
        let declared = parameters(&[("width", Kind::Integer), ("scene", Kind::Text)]);
        let filled = declared
            .fill(plan, &arguments(&["width=-16", "scene={width}"]))
            .unwrap();
        let expected: toml::Table = toml::from_str(
            r#"
            command = ["render", "--width", "-16", "{width}", "{presented}", "{other}"]
            json = { "/{width}/width" = "-16" }
            "#,
        )
        .unwrap();
        assert_eq!(filled, expected);
    }

    #[test]
    fn every_parameter_needs_one_argument_of_its_kind() {
        let declared = parameters(&[("width", Kind::Integer)]);
        let fill = |given: &[&str]| declared.fill(toml::Table::new(), &arguments(given));
        assert!(fill(&["width=16"]).is_ok());
        assert_eq!(fill(&[]), Err(ArgumentError::Missing("width".into())));
        assert_eq!(
            fill(&["width=16", "height=9"]),
            Err(ArgumentError::Unknown("height".into()))
        );
        assert_eq!(
            fill(&["width=16", "width=32"]),
            Err(ArgumentError::Twice("width".into()))
        );
        assert_eq!(
            fill(&["width=wide"]),
            Err(ArgumentError::Kind {
                name: "width".into(),
                value: "wide".into(),
                kind: Kind::Integer,
            })
        );
        let reserved = parameters(&[("presented", Kind::Text)]);
        assert_eq!(
            reserved.fill(toml::Table::new(), &arguments(&["presented=x"])),
            Err(ArgumentError::Reserved("presented".into()))
        );
    }
}
