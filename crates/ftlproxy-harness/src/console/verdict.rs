// SPDX-License-Identifier: GPL-3.0-only

use std::time::Duration;

use ftlproxy_exec::Source;
use ftlproxy_log::Expected;
use ftlproxy_plan::{BootRecord, Record};
use serde::{Deserialize, Serialize};

use super::{Finding, GuestObservation, Observed, Outcome, Received, Skipped};
use crate::artifact::Artifact;
use crate::engines::{
    EngineActivity, EngineCheck, EngineWork, StepSessions, Window, engine_checks,
};
use crate::qmp::RunState;
use crate::relay::{Denial, HostLog, RelayEnding};
use crate::transport::{RelayObservation, read_relay_observation};

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Verdict {
    pub outcome: Outcome,
    pub findings: Vec<Finding>,
    pub steps: Vec<StepVerdict>,
    pub skipped: Vec<Skipped>,
    pub emulated: bool,
    pub unexpected: Vec<Record>,
    pub boot: Option<BootRecord>,
    pub fatal: Vec<String>,
    #[serde(default)]
    pub interrupted: bool,
    pub halted: Option<RunState>,
    pub exit_status: Option<i32>,
    #[serde(deserialize_with = "read_relay_observation")]
    pub relay: Option<RelayObservation>,
    pub denied: Vec<Denial>,
    pub host_log: Option<HostLog>,
    pub missing_events: Vec<Expected>,
    pub vm_actions: Option<usize>,
    pub engine_activity: Option<EngineActivity>,
    pub busy_engines: Vec<EngineCheck>,
    pub seconds: Timings,
    pub artifacts: Vec<Artifact>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct StepVerdict {
    pub step: String,
    pub records: usize,
    pub ok: bool,
    pub sessions: Option<StepSessions>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Timings {
    pub init: Option<f64>,
    pub first_record: Option<f64>,
    pub total: f64,
}

impl Verdict {
    pub(crate) fn new(observed: Observed<'_>) -> Self {
        let Observed {
            plan,
            executor,
            observation,
            denied,
            host_log,
            missing_events,
            engine_activity,
            artifacts,
        } = observed;
        let GuestObservation {
            skipped,
            console,
            ending,
            relay,
            vm_actions,
        } = observation;
        let emulated = executor.is_some_and(Source::is_emulated);
        let steps: Vec<StepVerdict> = plan
            .steps
            .iter()
            .map(|step| {
                let records: Vec<(&Received, Window)> = console
                    .windows()
                    .filter(|(received, _)| received.record.step == step.name)
                    .collect();
                let sessions = match (records.as_slice(), &engine_activity) {
                    ([(_, window)], Some(activity)) => Some(activity.attribute(*window)),
                    _ => None,
                };
                StepVerdict {
                    step: step.name.clone(),
                    records: records.len(),
                    ok: matches!(records.as_slice(), [(received, _)] if received.record.ok),
                    sessions,
                }
            })
            .collect();
        let unexpected: Vec<Record> = console
            .records
            .into_iter()
            .map(|received| received.record)
            .filter(|record| !plan.steps.iter().any(|step| step.name == record.step))
            .collect();
        let sessions_of = |name: &str| {
            let step = steps.iter().find(|step| step.step == name);
            step.and_then(|step| step.sessions.as_ref())
        };
        let busy_engines = engine_checks(plan, engine_activity.as_ref(), sessions_of);
        let mut verdict = Self {
            outcome: Outcome::Passed,
            findings: Vec::new(),
            steps,
            skipped,
            emulated,
            unexpected,
            boot: console.boot,
            fatal: console.fatal,
            interrupted: ending.interrupted,
            halted: ending.halted,
            exit_status: ending.exit_status,
            relay,
            denied,
            host_log,
            missing_events,
            vm_actions,
            busy_engines,
            engine_activity,
            seconds: Timings {
                init: console.init.as_ref().map(Duration::as_secs_f64),
                first_record: console.first_record.as_ref().map(Duration::as_secs_f64),
                total: ending.total.as_secs_f64(),
            },
            artifacts,
        };
        verdict.findings = verdict.find();
        verdict.outcome = Outcome::of_all(verdict.findings.iter().map(Finding::outcome))
            .unwrap_or(Outcome::Passed);
        verdict
    }

    fn find(&self) -> Vec<Finding> {
        let mut findings = Vec::new();
        match self.boot.as_ref().filter(|boot| !boot.plan.started()) {
            Some(boot) => findings.push(Finding::PlanNotStarted(boot.clone())),
            None => findings.extend(self.steps.iter().filter_map(|step| self.step_finding(step))),
        }
        findings.extend(self.skipped.iter().cloned().map(Finding::StepSkipped));
        if self.emulated {
            findings.push(Finding::Emulated);
        }
        let unexpected = self.unexpected.iter().map(|record| record.step.clone());
        findings.extend(unexpected.map(|step| Finding::UnexpectedRecord { step }));
        findings.extend((self.fatal.iter().cloned()).map(|line| Finding::FatalLine { line }));
        if self.interrupted {
            findings.push(Finding::Interrupted);
        }
        findings.extend(match (self.halted, self.exit_status) {
            (Some(state), _) => Some(Finding::VmHalted { state }),
            (None, Some(0)) => None,
            (None, Some(status)) => Some(Finding::QemuExited { status }),
            (None, None) => Some(Finding::QemuSignaled),
        });
        findings.extend(match &self.relay {
            None | Some(RelayObservation::Spawned(RelayEnding::Exited(Some(0)))) => None,
            Some(RelayObservation::Spawned(RelayEnding::Exited(Some(status)))) => {
                Some(Finding::RelayExited { status: *status })
            }
            Some(RelayObservation::Spawned(RelayEnding::Exited(None))) => {
                Some(Finding::RelaySignaled)
            }
            Some(RelayObservation::Spawned(RelayEnding::Killed)) => Some(Finding::RelayKilled),
            Some(RelayObservation::External) => Some(Finding::RelayLogUnread),
        });
        findings.extend(self.denied.iter().cloned().map(Finding::DeniedInRelayLog));
        if let Some(host_log) = &self.host_log {
            let missing = host_log.missing.iter().copied();
            findings.extend(missing.map(|session| Finding::SessionMissingFromHostLog { session }));
            findings.extend((host_log.denied.iter().cloned()).map(Finding::DeniedInHostLog));
        }
        if !self.missing_events.is_empty() {
            let count = self.missing_events.len();
            findings.push(Finding::EventsMissingFromRelayLog { count });
        }
        if self.vm_actions == Some(0) {
            findings.push(Finding::VmNotActedOn);
        }
        findings.extend(self.busy_engines.iter().filter_map(|check| {
            let (step, engine) = (check.step.clone(), check.engine);
            match check.work {
                EngineWork::Busy => None,
                EngineWork::Idle => Some(Finding::EngineIdle { step, engine }),
                EngineWork::Unknown => Some(Finding::EngineWorkUnknown { step, engine }),
            }
        }));
        findings
    }

    fn step_finding(&self, step: &StepVerdict) -> Option<Finding> {
        let name = step.step.clone();
        match step.records {
            _ if step.ok => None,
            0 if self.interrupted => None,
            0 => Some(Finding::StepUnrecorded { step: name }),
            1 => Some(Finding::StepFailed { step: name }),
            records => Some(Finding::StepRecordedRepeatedly {
                step: name,
                records,
            }),
        }
    }
}

#[cfg(test)]
mod tests;
