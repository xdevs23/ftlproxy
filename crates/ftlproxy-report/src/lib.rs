// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt::Display;
use std::path::Path;
use std::process::ExitCode;
use std::{fs, io};

use ftlproxy_causes::causes;
use serde::Serialize;

pub use ftlproxy_causes::{NextStep, print_failure, write_failure};

pub trait Outcome: Serialize {
    fn passed(&self) -> bool;
}

/// # Panics
///
/// If serializing `report` fails, which happens only for a map whose keys are not strings.
#[must_use]
pub fn to_json(report: &impl Outcome) -> String {
    serde_json::to_string_pretty(report).expect("a report is JSON")
}

pub fn exit(report: &impl Outcome) -> ExitCode {
    println!("{}", to_json(report));
    if report.passed() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// # Errors
///
/// Fails when the file cannot be written.
pub fn write(report: &impl Outcome, path: &Path) -> io::Result<()> {
    fs::write(path, to_json(report) + "\n")
}

#[derive(Serialize)]
pub struct Failed<S, R> {
    step: S,
    #[serde(flatten)]
    cause: Cause<R>,
    error: String,
    next_step: &'static str,
}

#[derive(Serialize)]
#[serde(tag = "cause", rename_all = "snake_case")]
enum Cause<R> {
    Call { result: R },
    Found,
}

impl<S: NextStep, R> Failed<S, R> {
    pub fn call(step: S, result: R, error: &dyn Display) -> Self {
        Failed {
            next_step: step.next_step(),
            step,
            cause: Cause::Call { result },
            error: error.to_string(),
        }
    }

    pub fn found(step: S, error: &dyn Display) -> Self {
        Failed {
            next_step: step.next_step(),
            step,
            cause: Cause::Found,
            error: error.to_string(),
        }
    }

    pub fn of_error(step: S, result: Option<R>, error: &(dyn Error + 'static)) -> Self {
        let text = causes(error);
        match result {
            Some(result) => Failed::call(step, result, &text),
            None => Failed::found(step, &text),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use super::*;

    #[derive(Debug)]
    struct Reading(io::Error);

    impl Display for Reading {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("reading the input")
        }
    }

    impl Error for Reading {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    #[derive(Serialize)]
    #[serde(rename_all = "snake_case")]
    enum Step {
        Read,
    }

    impl NextStep for Step {
        fn next_step(&self) -> &'static str {
            "check the input"
        }
    }

    #[test]
    fn a_failure_shows_every_cause_of_its_error_and_the_next_step_of_its_step() {
        let error = Reading(io::Error::other("the disk is gone"));
        let found = Failed::<Step, i32>::of_error(Step::Read, None, &error);
        assert_eq!(
            serde_json::to_value(&found).unwrap(),
            serde_json::json!({
                "step": "read",
                "cause": "found",
                "error": "reading the input: the disk is gone",
                "next_step": "check the input",
            })
        );
        let call = Failed::of_error(Step::Read, Some(5), &error);
        assert_eq!(
            serde_json::to_value(&call).unwrap(),
            serde_json::json!({
                "step": "read",
                "cause": "call",
                "result": 5,
                "error": "reading the input: the disk is gone",
                "next_step": "check the input",
            })
        );
    }
}
