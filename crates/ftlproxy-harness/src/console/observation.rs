// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::time::Duration;

use ftlproxy_exec::Source;
use ftlproxy_log::Expected;
use ftlproxy_plan::{Plan, Requirement, Step};
use serde::{Deserialize, Serialize};

use super::Console;
use crate::artifact::Artifact;
use crate::engines::EngineActivity;
use crate::qmp::RunState;
use crate::relay::{Denial, HostLog};
use crate::transport::{RelayObservation, read_relay_observation};

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Ending {
    #[serde(default)]
    pub interrupted: bool,
    pub halted: Option<RunState>,
    pub exit_status: Option<i32>,
    pub total: Duration,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct GuestObservation {
    pub skipped: Vec<Skipped>,
    pub console: Console,
    pub ending: Ending,
    #[serde(deserialize_with = "read_relay_observation")]
    pub relay: Option<RelayObservation>,
    pub vm_actions: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct Observed<'a> {
    pub plan: &'a Plan,
    pub executor: Option<&'a Source>,
    pub observation: GuestObservation,
    pub denied: Vec<Denial>,
    pub host_log: Option<HostLog>,
    pub missing_events: Vec<Expected>,
    pub engine_activity: Option<EngineActivity>,
    pub artifacts: Vec<Artifact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Skipped {
    pub step: String,
    pub requires: Vec<Requirement>,
}

impl Skipped {
    pub(crate) fn of(step: &Step) -> Skipped {
        Skipped {
            step: step.name.clone(),
            requires: step.requires.clone(),
        }
    }
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}, which requires", self.step)?;
        for (index, requirement) in self.requires.iter().enumerate() {
            let separator = if index == 0 { " " } else { ", " };
            write!(f, "{separator}{requirement}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skipped_step_shows_what_it_requires() {
        let skipped = Skipped {
            step: "c".into(),
            requires: vec![Requirement::Replies],
        };
        assert_eq!(skipped.to_string(), r#""c", which requires replies"#);
    }
}
