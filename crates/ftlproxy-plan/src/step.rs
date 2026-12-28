// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::process::Command;
use std::time::Instant;

use serde::Serialize;

use self::check::Expect;
use self::device::{presented_device, transport_device};
use self::drm::{caller_sized_ioctl, drm_ioctls, syncobj};
use self::failure::StepFailure;
use self::kmsg::{Kmsg, Reading};
use crate::{Action, Identity, Run, Step, Values, command};

mod check;
mod device;
mod drm;
mod failure;
mod kmsg;
#[cfg(test)]
mod tests;

pub use check::check_output;
pub use failure::CheckFailure;

#[derive(Debug, Serialize)]
pub struct Outcome {
    pub step: String,
    pub ok: bool,
    pub failures: Vec<String>,
    pub seconds: f64,
    pub evidence: Evidence,
}

impl Outcome {
    /// # Panics
    ///
    /// Panics if `serde_json` cannot write the outcome as JSON.
    #[must_use]
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("an outcome is JSON")
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Evidence {
    None,
    Run(Captured),
    Syncobj { handle: u32 },
    DrmIoctls(Vec<IoctlResult>),
    CallerSizedIoctl { errno: Option<i32>, after: Vec<u8> },
    TransportDevice { functions: Vec<String> },
    PresentedDevice { function: String },
}

#[derive(Debug, Serialize)]
pub struct Captured {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Serialize)]
pub struct IoctlResult {
    pub name: String,
    pub errno: Option<i32>,
    pub reached: bool,
}

pub fn run(step: &Step, identity: Option<&Identity>, values: &mut Values) -> Outcome {
    let started = Instant::now();
    let outcome = |evidence, failures: Vec<String>| Outcome {
        step: step.name.clone(),
        ok: failures.is_empty(),
        failures,
        seconds: started.elapsed().as_secs_f64(),
        evidence,
    };
    let step = match step.fill(values) {
        Ok(step) => step,
        Err(error) => return outcome(Evidence::None, texts([StepFailure::Fill(error)])),
    };
    let mut failures = Vec::new();
    let kmsg = (!step.kernel_log.is_empty()).then(|| Kmsg::from_end(Reading::Waits));
    let held: Vec<File> = step
        .hold_open
        .iter()
        .filter_map(|path| {
            File::open(path)
                .map_err(|error| failures.push(StepFailure::HoldOpen { path, error }))
                .ok()
        })
        .collect();
    let (evidence, failed) = match &step.action {
        Action::Run(run) => run_command(run, identity),
        Action::Syncobj(node) => into_step_failures(syncobj(node)),
        Action::DrmIoctls(expected) => into_step_failures(drm_ioctls(expected)),
        Action::CallerSizedIoctl(expected) => into_step_failures(caller_sized_ioctl(expected)),
        Action::TransportDevice => into_step_failures(transport_device(values)),
        Action::PresentedDevice => into_step_failures(presented_device(values)),
        Action::ReleaseHello => (Evidence::None, Vec::new()),
    };
    failures.extend(failed);
    match kmsg {
        Some(Ok(mut kmsg)) => failures.extend(checks(kmsg.wait_for(&step.kernel_log, identity))),
        Some(Err(error)) => failures.push(StepFailure::Check(CheckFailure::KernelLog(error))),
        None => {}
    }
    failures.extend(checks(Expect::Present.failures(&step.exists)));
    failures.extend(checks(Expect::Absent.failures(&step.absent)));
    drop(held);
    outcome(evidence, texts(failures))
}

fn texts<'r>(failures: impl IntoIterator<Item = StepFailure<'r>>) -> Vec<String> {
    failures
        .into_iter()
        .map(|failure| ftlproxy_causes::causes(&failure))
        .collect()
}

fn checks(failures: Vec<CheckFailure<'_>>) -> impl Iterator<Item = StepFailure<'_>> {
    failures.into_iter().map(StepFailure::Check)
}

fn into_step_failures<'r, F: Into<StepFailure<'r>>>(
    (evidence, failures): (Evidence, Vec<F>),
) -> (Evidence, Vec<StepFailure<'r>>) {
    (evidence, failures.into_iter().map(Into::into).collect())
}

fn run_command<'r>(
    run: &'r Run,
    identity: Option<&'r Identity>,
) -> (Evidence, Vec<StepFailure<'r>>) {
    let Some((program, arguments)) = run.command.split_first() else {
        return (Evidence::None, vec![StepFailure::EmptyCommand]);
    };
    if let Some(path) = &run.json_file
        && path.exists()
    {
        return (
            Evidence::None,
            vec![StepFailure::JsonFileBeforeCommand(path)],
        );
    }
    match command::capture(Command::new(program).args(arguments).envs(&run.env)) {
        Ok(captured) => {
            let failures = checks(check_output(run, identity, &captured)).collect();
            (Evidence::Run(captured), failures)
        }
        Err(error) => (
            Evidence::None,
            vec![StepFailure::CommandStart { program, error }],
        ),
    }
}
