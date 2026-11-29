// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::error::Error;
use std::fmt;
use std::io;
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::string::FromUtf8Error;

use ftlproxy_plan::{
    BootRecord, KERNEL_LOG_UNWRITABLE_NEXT_STEP, KernelLogRecord as _, PlanService, open_kernel_log,
};
use ftlproxy_report::{NextStep, print_failure};
use serde::Deserialize;

const PLAN_SERVICE: &str = "ftlproxy-plan.service";

// Source of the properties: systemd.unit(5) of systemd 262,
// https://www.freedesktop.org/software/systemd/man/262/systemd.unit.html#Wants=, checked on
// 2026-11-24.
const START_REQUIREMENTS: &str = "--property=Requires,Requisite,BindsTo";

fn main() -> ExitCode {
    match write_boot_record() {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            print_failure("ftlproxy-boot-record", &failure);
            ExitCode::FAILURE
        }
    }
}

fn write_boot_record() -> Result<(), BootRecordError> {
    let record = BootRecord {
        plan: plan_service()?,
        failed_units: listed_units(&["--failed"])?,
        missing_dependencies: missing_dependencies()?,
    };
    open_kernel_log()
        .and_then(|mut kernel_log| record.write_to(&mut kernel_log))
        .map_err(BootRecordError::KmsgUnwritable)
}

fn plan_service() -> Result<PlanService, BootRecordError> {
    let show = |property| systemctl(&["show", "--value", "--property", property, PLAN_SERVICE]);
    Ok(PlanService {
        load: show("LoadState")?,
        active: show("ActiveState")?,
        result: show("Result")?,
        invocation: Some(show("InvocationID")?).filter(|id| !id.is_empty()),
    })
}

#[derive(Deserialize)]
struct ListedUnit {
    unit: String,
}

fn missing_dependencies() -> Result<Vec<String>, BootRecordError> {
    let not_found = listed_units(&["--all", "--state=not-found"])?;
    missing_requirements(PLAN_SERVICE, &not_found, |unit| {
        systemctl(&requirements_arguments(unit))
    })
}

fn requirements_arguments(unit: &str) -> [&str; 5] {
    ["show", "--value", START_REQUIREMENTS, "--", unit]
}

fn missing_requirements<E>(
    root: &str,
    not_found: &[String],
    mut requirements_of: impl FnMut(&str) -> Result<String, E>,
) -> Result<Vec<String>, E> {
    let mut needed = vec![root.to_owned()];
    let mut read = 0;
    while let Some(unit) = needed.get(read) {
        let requirements = requirements_of(unit)?;
        read += 1;
        for required in requirements.split_whitespace() {
            if !needed.iter().any(|unit| unit == required) {
                needed.push(required.to_owned());
            }
        }
    }
    needed.retain(|unit| not_found.contains(unit));
    Ok(needed)
}

fn listed_units(filters: &[&str]) -> Result<Vec<String>, BootRecordError> {
    let arguments = [&["list-units"], filters, &["--output=json"]].concat();
    let json = systemctl(&arguments)?;
    read_units(&json).map_err(|source| BootRecordError::UnitsUnreadable {
        arguments: kept(&arguments),
        source,
    })
}

fn read_units(json: &str) -> Result<Vec<String>, serde_json::Error> {
    let listed: Vec<ListedUnit> = serde_json::from_str(json)?;
    Ok(listed.into_iter().map(|listed| listed.unit).collect())
}

fn systemctl(arguments: &[&str]) -> Result<String, BootRecordError> {
    let output = Command::new("systemctl")
        .args(arguments)
        .stderr(Stdio::inherit())
        .output();
    let arguments = kept(arguments);
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            let status = output.status;
            return Err(BootRecordError::SystemctlFailed { arguments, status });
        }
        Err(source) => return Err(BootRecordError::SystemctlUnstartable { arguments, source }),
    };
    match String::from_utf8(output.stdout) {
        Ok(text) => Ok(text.trim_end().to_owned()),
        Err(source) => Err(BootRecordError::SystemctlOutputNotText { arguments, source }),
    }
}

fn kept(arguments: &[&str]) -> Vec<String> {
    arguments.iter().map(ToString::to_string).collect()
}

#[derive(Debug)]
enum BootRecordError {
    SystemctlUnstartable {
        arguments: Vec<String>,
        source: io::Error,
    },
    SystemctlFailed {
        arguments: Vec<String>,
        status: ExitStatus,
    },
    SystemctlOutputNotText {
        arguments: Vec<String>,
        source: FromUtf8Error,
    },
    UnitsUnreadable {
        arguments: Vec<String>,
        source: serde_json::Error,
    },
    KmsgUnwritable(io::Error),
}

impl fmt::Display for BootRecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BootRecordError::SystemctlUnstartable { arguments, .. } => {
                write!(f, "systemctl {} does not start", arguments.join(" "))
            }
            BootRecordError::SystemctlFailed { arguments, status } => {
                write!(f, "systemctl {} ended with {status}", arguments.join(" "))
            }
            BootRecordError::SystemctlOutputNotText { arguments, .. } => {
                write!(f, "systemctl {} printed no UTF-8", arguments.join(" "))
            }
            BootRecordError::UnitsUnreadable { arguments, .. } => {
                write!(
                    f,
                    "systemctl {} printed output that is not a JSON list of units",
                    arguments.join(" ")
                )
            }
            BootRecordError::KmsgUnwritable(_) => {
                f.write_str("the kernel log does not take the record")
            }
        }
    }
}

impl Error for BootRecordError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            BootRecordError::SystemctlUnstartable { source, .. }
            | BootRecordError::KmsgUnwritable(source) => Some(source),
            BootRecordError::SystemctlOutputNotText { source, .. } => Some(source),
            BootRecordError::UnitsUnreadable { source, .. } => Some(source),
            BootRecordError::SystemctlFailed { .. } => None,
        }
    }
}

impl NextStep for BootRecordError {
    fn next_step(&self) -> &'static str {
        match self {
            BootRecordError::SystemctlUnstartable { .. } => {
                "check that the PATH of the unit that runs ftlproxy-boot-record has systemctl"
            }
            BootRecordError::SystemctlFailed { .. } => {
                "read the error that systemctl printed on the console above this line"
            }
            BootRecordError::SystemctlOutputNotText { .. }
            | BootRecordError::UnitsUnreadable { .. } => {
                "check that the systemctl of PATH is that of the systemd of the NixOS system"
            }
            BootRecordError::KmsgUnwritable(_) => KERNEL_LOG_UNWRITABLE_NEXT_STEP,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use super::*;

    #[test]
    fn the_units_of_a_list_are_the_units_that_systemctl_lists() {
        let json = r#"[{"unit":"missing.mount","load":"loaded","active":"failed","sub":"failed","description":"/missing"}]"#;
        assert_eq!(read_units(json).unwrap(), ["missing.mount"]);
        assert_eq!(read_units("[]").unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_unit_whose_name_starts_with_a_dash_is_named_after_the_end_of_the_options() {
        let arguments = requirements_arguments("-.mount");
        let position = |wanted| arguments.iter().position(|argument| *argument == wanted);
        let unit = position("-.mount");
        assert!(
            position("--").is_some_and(|end_of_options| unit > Some(end_of_options)),
            "{arguments:?}"
        );
    }

    #[test]
    fn a_missing_unit_counts_whether_the_plan_service_or_a_unit_that_it_needs_requires_it() {
        let requirements = |unit: &str| {
            Ok::<_, Infallible>(
                match unit {
                    PLAN_SERVICE => "sysinit.target first.service\n\nmissing-directly.service",
                    "first.service" => {
                        "\nmissing-below.service sysinit.target\nftlproxy-plan.service"
                    }
                    _ => "",
                }
                .to_owned(),
            )
        };
        let not_found = [
            "unrelated.service",
            "missing-below.service",
            "missing-directly.service",
        ]
        .map(String::from);

        assert_eq!(
            missing_requirements(PLAN_SERVICE, &not_found, requirements),
            Ok(vec![
                "missing-directly.service".to_owned(),
                "missing-below.service".to_owned()
            ])
        );
    }
}
