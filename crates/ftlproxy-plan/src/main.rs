// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ftlproxy_guest_shares::{KernelLogUnwritten, SHARES};
use ftlproxy_plan::{
    KERNEL_LOG_UNWRITABLE_NEXT_STEP, KernelLogRecord as _, Plan, Record, Values, open_kernel_log,
    step,
};
use ftlproxy_report::{NextStep, print_failure};

fn main() -> ExitCode {
    let ran = (open_kernel_log().map_err(PlanUnfinished::KmsgUnopened)).and_then(|mut kmsg| {
        run(
            &SHARES.plan(),
            Path::new(SHARES.output.mount_point),
            &mut kmsg,
        )
    });
    let logged =
        (SHARES.write_kernel_log(Path::new("dmesg"))).map_err(PlanUnfinished::KernelLogUnwritten);
    let failures: Vec<PlanUnfinished> = [ran.err(), logged.err()].into_iter().flatten().collect();
    for failure in &failures {
        print_failure("ftlproxy-plan", failure);
    }
    if failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[derive(Debug)]
enum PlanUnfinished {
    PlanUnreadable {
        plan: PathBuf,
        source: io::Error,
    },
    PlanInvalid {
        plan: PathBuf,
        source: toml::de::Error,
    },
    KmsgUnopened(io::Error),
    OutcomeUnwritten {
        file: PathBuf,
        source: io::Error,
    },
    RecordUnwritten {
        step: String,
        source: io::Error,
    },
    KernelLogUnwritten(KernelLogUnwritten),
}

impl fmt::Display for PlanUnfinished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanUnfinished::PlanUnreadable { plan, .. } => {
                write!(f, "cannot read the plan {}", plan.display())
            }
            PlanUnfinished::PlanInvalid { plan, .. } => {
                write!(f, "the plan {} is not valid", plan.display())
            }
            PlanUnfinished::KmsgUnopened(_) => f.write_str("cannot open the kernel log"),
            PlanUnfinished::OutcomeUnwritten { file, .. } => {
                write!(f, "cannot write the outcome {}", file.display())
            }
            PlanUnfinished::RecordUnwritten { step, .. } => {
                write!(
                    f,
                    "cannot write the record of the step {step} to the kernel log"
                )
            }
            PlanUnfinished::KernelLogUnwritten(error) => error.fmt(f),
        }
    }
}

impl Error for PlanUnfinished {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            PlanUnfinished::PlanUnreadable { source, .. }
            | PlanUnfinished::OutcomeUnwritten { source, .. }
            | PlanUnfinished::RecordUnwritten { source, .. }
            | PlanUnfinished::KmsgUnopened(source) => Some(source),
            PlanUnfinished::PlanInvalid { source, .. } => Some(source),
            PlanUnfinished::KernelLogUnwritten(error) => error.source(),
        }
    }
}

impl NextStep for PlanUnfinished {
    fn next_step(&self) -> &'static str {
        match self {
            PlanUnfinished::PlanUnreadable { .. } => {
                "check that the share in is mounted and holds the plan"
            }
            PlanUnfinished::PlanInvalid { .. } => "fix the plan at the line that the error names",
            PlanUnfinished::KmsgUnopened(_) | PlanUnfinished::RecordUnwritten { .. } => {
                KERNEL_LOG_UNWRITABLE_NEXT_STEP
            }
            PlanUnfinished::OutcomeUnwritten { .. } => {
                "check that the share out is mounted and writable"
            }
            PlanUnfinished::KernelLogUnwritten(_) => {
                "check that the share out is writable and that the dmesg of PATH reads the kernel log"
            }
        }
    }
}

fn run(plan_file: &Path, out: &Path, kernel_log: &mut impl Write) -> Result<(), PlanUnfinished> {
    let text = fs::read_to_string(plan_file).map_err(|source| PlanUnfinished::PlanUnreadable {
        plan: plan_file.to_owned(),
        source,
    })?;
    let plan = Plan::parse(&text).map_err(|source| PlanUnfinished::PlanInvalid {
        plan: plan_file.to_owned(),
        source,
    })?;
    let mut values = Values::default();
    for (index, step) in plan.steps.iter().enumerate() {
        let outcome = step::run(step, plan.identity.as_ref(), &mut values);
        let file = out.join(format!("step-{index:02}-{}.json", file_name(&step.name)));
        fs::write(&file, outcome.to_json())
            .map_err(|source| PlanUnfinished::OutcomeUnwritten { file, source })?;
        let record = Record {
            step: outcome.step,
            ok: outcome.ok,
        };
        (record.write_to(kernel_log)).map_err(|source| PlanUnfinished::RecordUnwritten {
            step: record.step,
            source,
        })?;
    }
    Ok(())
}

fn file_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use ftlproxy_causes::causes;

    use super::*;

    const ONE_STEP: &str =
        "[[step]]\nname = \"probe line\"\naction.run = { command = [\"true\"] }\n";

    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(ErrorKind::PermissionDenied.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn plan_with(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let plan = dir.path().join("plan.toml");
        fs::write(&plan, text).unwrap();
        (dir, plan)
    }

    #[test]
    fn a_missing_plan_is_named_as_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("plan.toml");
        let error = run(&missing, dir.path(), &mut Vec::new()).unwrap_err();
        assert!(
            matches!(&error, PlanUnfinished::PlanUnreadable { plan, .. } if *plan == missing),
            "{error:?}"
        );
    }

    #[test]
    fn text_that_is_no_plan_is_named_as_invalid() {
        let (dir, plan) = plan_with("[[step]\n");
        let error = run(&plan, dir.path(), &mut Vec::new()).unwrap_err();
        assert!(
            matches!(&error, PlanUnfinished::PlanInvalid { plan: named, .. } if *named == plan),
            "{error:?}"
        );
    }

    #[test]
    fn an_outcome_that_cannot_be_written_is_named_by_its_file() {
        let (dir, plan) = plan_with(ONE_STEP);
        let out = dir.path().join("missing");
        let error = run(&plan, &out, &mut Vec::new()).unwrap_err();
        let expected = out.join("step-00-probe-line.json");
        assert!(
            matches!(&error, PlanUnfinished::OutcomeUnwritten { file, .. } if *file == expected),
            "{error:?}"
        );
    }

    #[test]
    fn a_record_that_the_kernel_log_refuses_is_named_by_its_step() {
        let (dir, plan) = plan_with(ONE_STEP);
        let error = run(&plan, dir.path(), &mut Closed).unwrap_err();
        assert!(
            matches!(&error, PlanUnfinished::RecordUnwritten { step, .. } if step == "probe line"),
            "{error:?}"
        );
    }

    #[test]
    fn a_plan_that_runs_writes_the_outcome_and_the_record() {
        let (dir, plan) = plan_with(ONE_STEP);
        let mut kernel_log = Vec::new();
        run(&plan, dir.path(), &mut kernel_log).unwrap();
        assert!(dir.path().join("step-00-probe-line.json").is_file());
        let line = String::from_utf8(kernel_log).unwrap();
        let record = Record::from_console(&line);
        assert_eq!(
            record,
            Some(Record {
                step: "probe line".into(),
                ok: true
            })
        );
    }

    #[test]
    fn the_chain_names_the_operation_then_its_cause() {
        let error = PlanUnfinished::OutcomeUnwritten {
            file: "/out/step-00-a.json".into(),
            source: ErrorKind::NotFound.into(),
        };
        assert_eq!(
            causes(&error),
            "cannot write the outcome /out/step-00-a.json: entity not found"
        );
    }
}
