// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::iter;
use std::path::PathBuf;

use ftlproxy_report::Outcome;
use serde::Serialize;

use crate::capture::{Comparison, Recording};
use crate::drm::DrmDevice;
use crate::process::Exited;
use crate::scene::{Action, Size, State};

#[derive(Default, Serialize)]
pub(crate) struct Report {
    pub capture: Option<Capture>,
    pub outputs: Vec<String>,
    pub compositor: Option<Compositor>,
    pub window: Option<Size>,
    pub states: Vec<CapturedState>,
    pub recording: Option<Recording>,
    pub failed: Option<Failed>,
}

impl Outcome for Report {
    fn passed(&self) -> bool {
        self.failed.is_none() && (self.states.iter()).all(|state| state.comparison.matched())
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Capture {
    Offscreen,
}

#[derive(Serialize)]
pub(crate) struct Compositor {
    pub program: &'static str,
    pub device: String,
    #[serde(flatten)]
    pub node: DrmDevice,
}

#[derive(Serialize)]
pub(crate) struct CapturedState {
    pub input: Option<Action>,
    pub state: State,
    pub screenshot: PathBuf,
    pub comparison: Comparison,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Step {
    Output,
    Compositor,
    Input,
    Recording,
    Client,
    Screenshot,
    Stop,
}

#[derive(Serialize)]
pub(crate) struct Failed {
    step: Step,
    #[serde(flatten)]
    cause: Cause,
    error: String,
}

#[derive(Serialize)]
#[serde(tag = "cause", rename_all = "snake_case")]
enum Cause {
    Exited {
        program: &'static str,
        code: Option<i32>,
        signal: Option<i32>,
        log: PathBuf,
    },
    Found,
}

impl Failed {
    pub(crate) fn of(step: Step, error: &(dyn Error + 'static)) -> Failed {
        let exited = iter::successors(Some(error), |&error| error.source())
            .find_map(|error| error.downcast_ref::<Exited>());
        let cause = exited.map_or(Cause::Found, |exited| Cause::Exited {
            program: exited.program,
            code: exited.status.code(),
            signal: exited.signal(),
            log: exited.log.clone(),
        });
        Failed {
            step,
            cause,
            error: error.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use serde_json::json;

    use super::*;
    use crate::capture::CaptureError;
    use crate::process::EndError;

    #[test]
    fn the_end_of_a_program_among_the_causes_is_the_cause() {
        let wait_status_of_exit_code_1 = 1 << 8;
        let exited = Exited {
            program: "grim",
            status: ExitStatus::from_raw(wait_status_of_exit_code_1),
            log: "grim-key.log".into(),
        };
        let error = CaptureError::End(EndError::Exited(exited));
        assert_eq!(
            serde_json::to_value(Failed::of(Step::Screenshot, &error)).unwrap(),
            json!({
                "step": "screenshot",
                "cause": "exited",
                "program": "grim",
                "code": 1,
                "signal": null,
                "log": "grim-key.log",
                "error": error.to_string(),
            })
        );
        let error = io::Error::other("the disk is full");
        assert_eq!(
            serde_json::to_value(Failed::of(Step::Output, &error)).unwrap(),
            json!({"step": "output", "cause": "found", "error": "the disk is full"})
        );
    }
}
