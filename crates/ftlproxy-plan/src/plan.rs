// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::path::PathBuf;

use ftlproxy_log::{CountedClass, Expected};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use crate::parameter::Parameters;
use crate::pattern::FillError;
use crate::value::ValueNotFound;
use crate::{
    Action, Argument, CallerSizedIoctl, DriverIoctlsError, DrmIoctls, Identity, Pattern, Run,
    Values,
};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[serde(default)]
    pub hello: Hello,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub drivers: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_log: Vec<Expected>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_relay_log: Option<Vec<Expected>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub busy_engines: Vec<CountedClass>,
    #[serde(
        rename = "around_call",
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "unique_calls"
    )]
    pub around_calls: Vec<AroundCall>,
    #[serde(rename = "step", deserialize_with = "unique_names")]
    pub steps: Vec<Step>,
}

impl Plan {
    /// # Errors
    ///
    /// Fails when the text is not a plan.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        Plan::parse_with(text, &[])
    }

    /// # Errors
    ///
    /// Fails when the text is not a plan, or the arguments do not fit its parameters.
    pub fn parse_with(text: &str, arguments: &[Argument]) -> Result<Self, toml::de::Error> {
        let mut document: toml::Table = toml::from_str(text)?;
        let parameters: Parameters = match document.remove("parameters") {
            Some(declared) => declared.try_into()?,
            None => Parameters::default(),
        };
        let plan: Plan = (parameters.fill(document, arguments))
            .map_err(toml::de::Error::custom)?
            .try_into()?;
        let releases = plan.steps.iter().find(|step| step.releases_hello());
        if let (Hello::Answered, Some(step)) = (plan.hello, releases) {
            return Err(toml::de::Error::custom(format!(
                "the step {:?} releases Hello, which the plan does not delay",
                step.name
            )));
        }
        let unscoped = plan
            .ioctl_numbers()
            .next()
            .filter(|_| plan.drivers.is_empty());
        match unscoped {
            Some(nr) => Err(toml::de::Error::custom(format!(
                "the plan names the ioctl {nr:#x}, whose meaning depends on the DRM driver, and \
                 lists no drivers"
            ))),
            None => Ok(plan),
        }
    }

    fn ioctl_numbers(&self) -> impl Iterator<Item = u32> {
        let steps = (self.steps.iter()).flat_map(|step| {
            step.relay_log
                .iter()
                .chain(step.direct_relay_log.iter().flatten())
        });
        let events = (self.relay_log.iter())
            .chain(self.direct_relay_log.iter().flatten())
            .chain(steps);
        let calls = events.filter_map(|expected| match expected {
            Expected::Call { nr, .. } => Some(*nr),
            Expected::Request(_) | Expected::SessionClosed => None,
        });
        let actions = (self.steps.iter()).filter_map(|step| step.action.unscoped_driver_ioctl());
        self.around_calls
            .iter()
            .map(|around| around.call)
            .chain(calls)
            .chain(actions)
    }

    /// # Errors
    ///
    /// Fails with [`DriverIoctlsError`].
    pub fn fill_driver_ioctls(
        &mut self,
        table: impl Fn(&str) -> Option<&'static [Option<ftlproxy_uapi::Ioctl>]>,
    ) -> Result<(), DriverIoctlsError> {
        for step in &mut self.steps {
            if let Action::DrmIoctls(drm) = &mut step.action {
                drm.fill_commands(&table)?;
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn runs_on(&self, driver: &str) -> bool {
        self.drivers.is_empty() || self.drivers.contains(driver)
    }

    /// # Errors
    ///
    /// Fails with [`UnlistedDriver`].
    pub fn check_driver(&self, driver: &str) -> Result<(), UnlistedDriver> {
        if self.runs_on(driver) {
            Ok(())
        } else {
            Err(UnlistedDriver {
                driver: driver.to_owned(),
                listed: self.drivers.clone(),
            })
        }
    }

    /// # Errors
    ///
    /// Fails when the plan has a value that TOML cannot write.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    pub fn use_direct_relay_logs(&mut self) {
        if let Some(expected) = self.direct_relay_log.take() {
            self.relay_log = expected;
        }
        for step in &mut self.steps {
            if let Some(expected) = step.direct_relay_log.take() {
                step.relay_log = expected;
            }
        }
    }

    pub fn required_relay_events(&self) -> impl Iterator<Item = &[Expected]> {
        let steps = self.steps.iter().map(|step| step.relay_log.as_slice());
        std::iter::once(self.relay_log.as_slice()).chain(steps)
    }

    #[must_use]
    pub fn requires_relay_events(&self) -> bool {
        (self.required_relay_events()).any(|expected| !expected.is_empty())
    }

    #[must_use]
    pub fn requires_busy_engines(&self) -> bool {
        !self.busy_engines.is_empty()
            || (self.steps.iter()).any(|step| !step.busy_engines.is_empty())
    }
}

fn unique_calls<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<AroundCall>, D::Error> {
    let around = Vec::<AroundCall>::deserialize(deserializer)?;
    let mut calls = BTreeSet::new();
    match around.iter().find(|around| !calls.insert(around.call)) {
        Some(twice) => Err(D::Error::custom(format!(
            "two around_call tables have the call {:#x}",
            twice.call
        ))),
        None => Ok(around),
    }
}

fn unique_names<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Step>, D::Error> {
    let steps = Vec::<Step>::deserialize(deserializer)?;
    let mut names = BTreeSet::new();
    match steps.iter().find(|step| !names.insert(&step.name)) {
        Some(step) => Err(D::Error::custom(format!(
            "two steps are named {:?}",
            step.name
        ))),
        None => Ok(steps),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct UnlistedDriver {
    pub driver: String,
    pub listed: BTreeSet<String>,
}

impl fmt::Display for UnlistedDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the plan runs on the DRM drivers {:?}, and the device has the driver {:?}",
            self.listed, self.driver
        )
    }
}

impl Error for UnlistedDriver {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VmAction {
    StopAndContinue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AroundCall {
    pub call: u32,
    pub vm: VmAction,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Hello {
    #[default]
    Answered,
    Delayed,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<Requirement>,
    pub action: Action,
    #[serde(default)]
    pub hold_open: Vec<PathBuf>,
    #[serde(default)]
    pub exists: Vec<PathBuf>,
    #[serde(default)]
    pub absent: Vec<PathBuf>,
    #[serde(default)]
    pub kernel_log: Vec<Pattern>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_log: Vec<Expected>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_relay_log: Option<Vec<Expected>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub busy_engines: Vec<CountedClass>,
}

impl Step {
    #[must_use]
    pub fn releases_hello(&self) -> bool {
        matches!(self.action, Action::ReleaseHello)
    }

    /// # Errors
    ///
    /// Fails for a placeholder of a value that no step found yet.
    pub fn fill(&self, values: &Values) -> Result<Step, FillError> {
        let text = |text: &String| values.fill_text(text);
        let path = |path: &PathBuf| values.fill_text(&path.to_string_lossy()).map(PathBuf::from);
        let paths = |paths: &[PathBuf]| paths.iter().map(path).collect::<Result<_, _>>();
        let patterns = |patterns: &[Pattern]| {
            patterns
                .iter()
                .map(|pattern| pattern.fill(values))
                .collect::<Result<_, _>>()
        };
        let action = match &self.action {
            Action::Run(run) => Action::Run(Run {
                command: run.command.iter().map(text).collect::<Result<_, _>>()?,
                env: (run.env.iter())
                    .map(|(name, value)| Ok((name.clone(), text(value)?)))
                    .collect::<Result<_, FillError>>()?,
                status: run.status,
                stdout: patterns(&run.stdout)?,
                stderr: patterns(&run.stderr)?,
                json: (run.json.iter())
                    .map(|(pointer, value)| Ok((text(pointer)?, fill_json(value, values)?)))
                    .collect::<Result<_, FillError>>()?,
                json_matches: (run.json_matches.iter())
                    .map(|(pointer, pattern)| Ok((text(pointer)?, pattern.fill(values)?)))
                    .collect::<Result<_, FillError>>()?,
                identity: (run.identity.iter())
                    .map(|(pointer, field)| Ok((text(pointer)?, *field)))
                    .collect::<Result<_, FillError>>()?,
                json_file: run.json_file.as_ref().map(path).transpose()?,
                json_files: run.json_files.iter().map(text).collect::<Result<_, _>>()?,
            }),
            Action::Syncobj(node) => Action::Syncobj(path(node)?),
            Action::DrmIoctls(drm) => Action::DrmIoctls(DrmIoctls {
                node: path(&drm.node)?,
                errno: drm.errno,
                driver: drm.driver.clone(),
                commands: drm.commands.clone(),
            }),
            Action::CallerSizedIoctl(call) => Action::CallerSizedIoctl(CallerSizedIoctl {
                node: path(&call.node)?,
                ..call.clone()
            }),
            Action::TransportDevice => Action::TransportDevice,
            Action::PresentedDevice => Action::PresentedDevice,
            Action::ReleaseHello => Action::ReleaseHello,
        };
        Ok(Step {
            name: self.name.clone(),
            requires: self.requires.clone(),
            action,
            hold_open: paths(&self.hold_open)?,
            exists: paths(&self.exists)?,
            absent: paths(&self.absent)?,
            kernel_log: patterns(&self.kernel_log)?,
            relay_log: self.relay_log.clone(),
            direct_relay_log: self.direct_relay_log.clone(),
            busy_engines: self.busy_engines.clone(),
        })
    }
}

fn fill_json(
    value: &serde_json::Value,
    values: &Values,
) -> Result<serde_json::Value, ValueNotFound> {
    use serde_json::Value as Json;
    Ok(match value {
        Json::String(text) => Json::String(values.fill_text(text)?),
        Json::Array(items) => Json::Array(
            (items.iter())
                .map(|item| fill_json(item, values))
                .collect::<Result<_, _>>()?,
        ),
        Json::Object(fields) => Json::Object(
            (fields.iter())
                .map(|(name, field)| Ok((name.clone(), fill_json(field, values)?)))
                .collect::<Result<_, ValueNotFound>>()?,
        ),
        Json::Null | Json::Bool(_) | Json::Number(_) => value.clone(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Requirement {
    Replies,
    Work,
}

impl fmt::Display for Requirement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Requirement::Replies => "replies",
            Requirement::Work => "work",
        })
    }
}

#[cfg(test)]
mod tests;
