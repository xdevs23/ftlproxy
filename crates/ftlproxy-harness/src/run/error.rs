// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::path::PathBuf;
use std::process::ExitStatus;
use std::{fmt, io};

use ftlproxy_causes::{causes, recorded_failure_line};
use ftlproxy_exec::{DEVICE_UNANSWERED_NEXT_STEP, OpenError, Source};
use ftlproxy_host_driver::UnservedDriver;
use ftlproxy_plan::DriverIoctlsError;
use ftlproxy_qemu::DriveFileUnfit;
use ftlproxy_report::NextStep;
use serde::{Deserialize, Serialize};

use super::Uncollected;
use crate::around::AroundError;
use crate::booted::{GuestUnbootable, NoGuestToBoot};
use crate::evidence::EvidenceFileError;
use crate::guest::BootError;
use crate::guests::{
    EnvironmentPathUnset, GuestsUnavailable, MissingFromManifest, PROBE, TEST_RELAY,
};
use crate::interrupts::InterruptsError;
use crate::judge::JudgeError;
use crate::next_step::RUN_DIR_WRITABLE;
use crate::relay::BackendError;
use crate::sockets::RunSocketsError;
use crate::transport::PlanNeedUnmet;

#[derive(Debug)]
pub(crate) enum CollectError {
    HostLogWithoutExecutor,
    HostLogUnresolvable {
        dir: PathBuf,
        source: io::Error,
    },
    NotInManifest(MissingFromManifest),
    RelaySocketWithoutExecutor,
    NoTestRelay,
    NoProbe,
    PlanUnreadable {
        plan: PathBuf,
        source: io::Error,
    },
    PlanInvalid {
        plan: PathBuf,
        source: toml::de::Error,
    },
    PlanDriverUnserved {
        plan: PathBuf,
        source: UnservedDriver,
    },
    DriverIoctlsUnknown {
        plan: PathBuf,
        source: DriverIoctlsError,
    },
    PlanNeedUnmet {
        plan: PathBuf,
        source: PlanNeedUnmet,
    },
    GuestUnbootable(GuestUnbootable),
    ModuleUnreadable {
        module: PathBuf,
        source: io::Error,
    },
    SnapshotUnreadable {
        snapshot: PathBuf,
        source: io::Error,
    },
    ExecutorUnopenable {
        executor: Source,
        source: OpenError,
    },
    IdentityUnread {
        executor: Source,
        source: io::Error,
    },
    PlanUnnamed(PathBuf),
    EvidenceDirUncreatable {
        dir: PathBuf,
        source: io::Error,
    },
    EvidenceDirUnresolvable {
        dir: PathBuf,
        source: io::Error,
    },
    RunDirUncreatable {
        dir: PathBuf,
        source: io::Error,
    },
    GuestPlanUnserializable(toml::ser::Error),
    RunFileUnwritable {
        file: PathBuf,
        source: io::Error,
    },
    ProbeUnstartable(io::Error),
    ProbeFailed {
        executor: Source,
        status: ExitStatus,
    },
    InputsUnwritable(EvidenceFileError),
    StoreImageUnfit(DriveFileUnfit),
    SocketsUnplaced(RunSocketsError),
    BackendUnstartable(BackendError),
    Interrupts(InterruptsError),
    DelayedCallsUnconnected(BackendError),
    AroundCallsUnstartable(AroundError),
    Boot(BootError<BackendError>),
    BackendUnfinished(BackendError),
    AroundCallsUnfinished(AroundError),
    KernelLogUnmoved {
        file: PathBuf,
        source: io::Error,
    },
    CollectedUnwritable(EvidenceFileError),
}

impl fmt::Display for CollectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CollectError::HostLogWithoutExecutor => f.write_str("--host-log needs an executor"),
            CollectError::RelaySocketWithoutExecutor => {
                f.write_str("--relay-socket needs an executor")
            }
            CollectError::NoTestRelay => {
                f.write_str("a run that starts its relay needs ftlproxy-test-relay")
            }
            CollectError::NoProbe => f.write_str("a run with an executor needs ftlproxy-probe"),
            CollectError::HostLogUnresolvable { dir: path, .. }
            | CollectError::PlanUnreadable { plan: path, .. }
            | CollectError::PlanInvalid { plan: path, .. }
            | CollectError::PlanDriverUnserved { plan: path, .. }
            | CollectError::DriverIoctlsUnknown { plan: path, .. }
            | CollectError::PlanNeedUnmet { plan: path, .. }
            | CollectError::ModuleUnreadable { module: path, .. }
            | CollectError::SnapshotUnreadable { snapshot: path, .. }
            | CollectError::EvidenceDirUncreatable { dir: path, .. }
            | CollectError::EvidenceDirUnresolvable { dir: path, .. }
            | CollectError::RunDirUncreatable { dir: path, .. }
            | CollectError::RunFileUnwritable { file: path, .. }
            | CollectError::KernelLogUnmoved { file: path, .. } => write!(f, "{}", path.display()),
            CollectError::ExecutorUnopenable { executor, .. } => write!(f, "{executor}"),
            CollectError::IdentityUnread { executor, .. } => {
                write!(f, "the identity of the device of {executor}")
            }
            CollectError::PlanUnnamed(plan) => {
                write!(f, "the plan {} has no file name", plan.display())
            }
            CollectError::GuestPlanUnserializable(_) => {
                f.write_str("cannot write the plan for the guest as TOML")
            }
            CollectError::ProbeUnstartable(_) => f.write_str("cannot start ftlproxy-probe"),
            CollectError::ProbeFailed { executor, status } => write!(
                f,
                "ftlproxy-probe queries --executor {executor} ended with {status}"
            ),
            CollectError::SocketsUnplaced(_) => f.write_str("cannot place the sockets of the run"),
            CollectError::NotInManifest(_) => {
                f.write_str("cannot find the guest of the run in the manifest of the guests")
            }
            CollectError::GuestUnbootable(_) => f.write_str("cannot boot the guest of the run"),
            CollectError::InputsUnwritable(_) => f.write_str("cannot write the inputs of the run"),
            CollectError::StoreImageUnfit(_) => {
                f.write_str("cannot give the guest its store image as a drive")
            }
            CollectError::BackendUnstartable(_) => f.write_str("cannot start the backend"),
            CollectError::Interrupts(error) => error.fmt(f),
            CollectError::DelayedCallsUnconnected(_) => {
                f.write_str("the backend does not connect for the calls that it delays")
            }
            CollectError::AroundCallsUnstartable(_) => f.write_str(
                "cannot start acting on the VM around the calls that the backend delays",
            ),
            CollectError::Boot(_) => f.write_str("cannot run the guest"),
            CollectError::BackendUnfinished(_) => {
                f.write_str("cannot end the backend after the guest")
            }
            CollectError::AroundCallsUnfinished(_) => {
                f.write_str("cannot act on the VM around the calls that the backend delayed")
            }
            CollectError::CollectedUnwritable(_) => {
                f.write_str("cannot write what the run collected")
            }
        }
    }
}

impl Error for CollectError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            CollectError::HostLogWithoutExecutor
            | CollectError::RelaySocketWithoutExecutor
            | CollectError::NoTestRelay
            | CollectError::NoProbe
            | CollectError::PlanUnnamed(_)
            | CollectError::ProbeFailed { .. } => None,
            CollectError::HostLogUnresolvable { source, .. }
            | CollectError::PlanUnreadable { source, .. }
            | CollectError::ModuleUnreadable { source, .. }
            | CollectError::SnapshotUnreadable { source, .. }
            | CollectError::IdentityUnread { source, .. }
            | CollectError::EvidenceDirUncreatable { source, .. }
            | CollectError::EvidenceDirUnresolvable { source, .. }
            | CollectError::RunDirUncreatable { source, .. }
            | CollectError::RunFileUnwritable { source, .. }
            | CollectError::ProbeUnstartable(source)
            | CollectError::KernelLogUnmoved { source, .. } => Some(source),
            CollectError::PlanInvalid { source, .. } => Some(source),
            CollectError::PlanDriverUnserved { source, .. } => Some(source),
            CollectError::DriverIoctlsUnknown { source, .. } => Some(source),
            CollectError::PlanNeedUnmet { source, .. } => Some(source),
            CollectError::ExecutorUnopenable { source, .. } => Some(source),
            CollectError::GuestPlanUnserializable(source) => Some(source),
            CollectError::NotInManifest(error) => Some(error),
            CollectError::GuestUnbootable(reason) => Some(reason),
            CollectError::InputsUnwritable(error) | CollectError::CollectedUnwritable(error) => {
                Some(error)
            }
            CollectError::BackendUnstartable(error)
            | CollectError::DelayedCallsUnconnected(error)
            | CollectError::BackendUnfinished(error) => Some(error),
            CollectError::AroundCallsUnstartable(error)
            | CollectError::AroundCallsUnfinished(error) => Some(error),
            CollectError::SocketsUnplaced(error) => Some(error),
            CollectError::StoreImageUnfit(error) => Some(error),
            CollectError::Boot(error) => Some(error),
            CollectError::Interrupts(error) => error.source(),
        }
    }
}

impl NextStep for CollectError {
    fn next_step(&self) -> &'static str {
        match self {
            CollectError::HostLogWithoutExecutor => {
                "give the run the --executor of the host service that wrote the log, or leave out --host-log"
            }
            CollectError::HostLogUnresolvable { .. } => {
                "check that the directory of --host-log exists and that the harness may read it"
            }
            CollectError::NotInManifest(missing) => missing.next_step(),
            CollectError::RelaySocketWithoutExecutor => {
                "give the run the --executor that the relay on --relay-socket serves, or leave out --relay-socket"
            }
            CollectError::NoTestRelay => TEST_RELAY.next_step(),
            CollectError::NoProbe => PROBE.next_step(),
            CollectError::PlanUnreadable { .. } => {
                "check that the plan file exists and that the harness may read it"
            }
            CollectError::PlanInvalid { .. } => {
                "fix the plan at the line that the error names, or pass each parameter it has with --param"
            }
            CollectError::PlanDriverUnserved { .. } => {
                "correct the name of the DRM driver in the drivers of the plan to one that a vendor of ftlproxy-vendors serves"
            }
            CollectError::DriverIoctlsUnknown { .. } => {
                "name in the driver of each drm_ioctls step of the plan a DRM driver that a vendor of ftlproxy-vendors serves"
            }
            CollectError::PlanNeedUnmet { source, .. } => source.next_step(),
            CollectError::GuestUnbootable(reason) => reason.next_step(),
            CollectError::ModuleUnreadable { .. } => {
                "check that the module of the run, from --module or the manifest of the guests in FTLPROXY_GUESTS, exists and that the harness may read it"
            }
            CollectError::SnapshotUnreadable { .. } => {
                "check that the snapshot of --executor exists and that the harness may read it"
            }
            CollectError::ExecutorUnopenable { source, .. } => source.next_step(),
            CollectError::IdentityUnread { .. } => DEVICE_UNANSWERED_NEXT_STEP,
            CollectError::PlanUnnamed(_) => {
                "pass a plan by the path of its file, such as tests/plans/exec.toml"
            }
            CollectError::EvidenceDirUncreatable { .. }
            | CollectError::EvidenceDirUnresolvable { .. } => {
                "check that the directory that receives the run directory is writable and has space left"
            }
            CollectError::RunDirUncreatable { .. }
            | CollectError::RunFileUnwritable { .. }
            | CollectError::KernelLogUnmoved { .. } => RUN_DIR_WRITABLE,
            CollectError::GuestPlanUnserializable(_) => {
                "this is a defect of the harness: keep the plan of the run, which it read and cannot write back as TOML"
            }
            CollectError::ProbeUnstartable(_) => {
                "check that FTLPROXY_PROBE names ftlproxy-probe and that it runs on this machine"
            }
            CollectError::ProbeFailed { .. } => {
                "read the error that ftlproxy-probe printed above this line"
            }
            CollectError::InputsUnwritable(error) | CollectError::CollectedUnwritable(error) => {
                error.next_step()
            }
            CollectError::SocketsUnplaced(error) => error.next_step(),
            CollectError::StoreImageUnfit(_) => {
                "give the store image of the guest by its absolute path in the manifest of the guests in FTLPROXY_GUESTS"
            }
            CollectError::BackendUnstartable(error)
            | CollectError::DelayedCallsUnconnected(error)
            | CollectError::BackendUnfinished(error) => error.next_step(),
            CollectError::AroundCallsUnstartable(error)
            | CollectError::AroundCallsUnfinished(error) => error.next_step(),
            CollectError::Interrupts(error) => error.next_step(),
            CollectError::Boot(error) => error.next_step(),
        }
    }
}

impl From<NoGuestToBoot> for CollectError {
    fn from(error: NoGuestToBoot) -> CollectError {
        match error {
            NoGuestToBoot::NotInManifest(missing) => CollectError::NotInManifest(missing),
            NoGuestToBoot::Unbootable(reason) => CollectError::GuestUnbootable(reason),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CollectStep {
    HostLogWithoutExecutor,
    HostLogUnresolvable,
    NotInManifest,
    RelaySocketWithoutExecutor,
    NoTestRelay,
    NoProbe,
    PlanUnreadable,
    PlanInvalid,
    PlanDriverUnserved,
    DriverIoctlsUnknown,
    PlanNeedUnmet,
    GuestUnbootable,
    ModuleUnreadable,
    SnapshotUnreadable,
    ExecutorUnopenable,
    IdentityUnread,
    PlanUnnamed,
    EvidenceDirUncreatable,
    EvidenceDirUnresolvable,
    RunDirUncreatable,
    GuestPlanUnserializable,
    RunFileUnwritable,
    ProbeUnstartable,
    ProbeFailed,
    InputsUnwritable,
    #[serde(alias = "monitor_dir_uncreatable")]
    SocketsUnplaced,
    StoreImageUnfit,
    BackendUnstartable,
    DelayedCallsUnconnected,
    AroundCallsUnstartable,
    Interrupts,
    Boot,
    BackendUnfinished,
    AroundCallsUnfinished,
    KernelLogUnmoved,
    CollectedUnwritable,
    #[serde(other)]
    Unknown,
}

impl CollectError {
    fn step(&self) -> CollectStep {
        match self {
            CollectError::HostLogWithoutExecutor => CollectStep::HostLogWithoutExecutor,
            CollectError::HostLogUnresolvable { .. } => CollectStep::HostLogUnresolvable,
            CollectError::NotInManifest(_) => CollectStep::NotInManifest,
            CollectError::RelaySocketWithoutExecutor => CollectStep::RelaySocketWithoutExecutor,
            CollectError::NoTestRelay => CollectStep::NoTestRelay,
            CollectError::NoProbe => CollectStep::NoProbe,
            CollectError::PlanUnreadable { .. } => CollectStep::PlanUnreadable,
            CollectError::PlanInvalid { .. } => CollectStep::PlanInvalid,
            CollectError::PlanDriverUnserved { .. } => CollectStep::PlanDriverUnserved,
            CollectError::DriverIoctlsUnknown { .. } => CollectStep::DriverIoctlsUnknown,
            CollectError::PlanNeedUnmet { .. } => CollectStep::PlanNeedUnmet,
            CollectError::GuestUnbootable(_) => CollectStep::GuestUnbootable,
            CollectError::ModuleUnreadable { .. } => CollectStep::ModuleUnreadable,
            CollectError::SnapshotUnreadable { .. } => CollectStep::SnapshotUnreadable,
            CollectError::ExecutorUnopenable { .. } => CollectStep::ExecutorUnopenable,
            CollectError::IdentityUnread { .. } => CollectStep::IdentityUnread,
            CollectError::PlanUnnamed(_) => CollectStep::PlanUnnamed,
            CollectError::EvidenceDirUncreatable { .. } => CollectStep::EvidenceDirUncreatable,
            CollectError::EvidenceDirUnresolvable { .. } => CollectStep::EvidenceDirUnresolvable,
            CollectError::RunDirUncreatable { .. } => CollectStep::RunDirUncreatable,
            CollectError::GuestPlanUnserializable(_) => CollectStep::GuestPlanUnserializable,
            CollectError::RunFileUnwritable { .. } => CollectStep::RunFileUnwritable,
            CollectError::ProbeUnstartable(_) => CollectStep::ProbeUnstartable,
            CollectError::ProbeFailed { .. } => CollectStep::ProbeFailed,
            CollectError::InputsUnwritable(_) => CollectStep::InputsUnwritable,
            CollectError::SocketsUnplaced(_) => CollectStep::SocketsUnplaced,
            CollectError::StoreImageUnfit(_) => CollectStep::StoreImageUnfit,
            CollectError::BackendUnstartable(_) => CollectStep::BackendUnstartable,
            CollectError::DelayedCallsUnconnected(_) => CollectStep::DelayedCallsUnconnected,
            CollectError::AroundCallsUnstartable(_) => CollectStep::AroundCallsUnstartable,
            CollectError::Interrupts(_) => CollectStep::Interrupts,
            CollectError::Boot(_) => CollectStep::Boot,
            CollectError::BackendUnfinished(_) => CollectStep::BackendUnfinished,
            CollectError::AroundCallsUnfinished(_) => CollectStep::AroundCallsUnfinished,
            CollectError::KernelLogUnmoved { .. } => CollectStep::KernelLogUnmoved,
            CollectError::CollectedUnwritable(_) => CollectStep::CollectedUnwritable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct CollectFailure {
    pub step: CollectStep,
    pub causes: String,
    pub next_step: Option<String>,
}

impl CollectFailure {
    pub(crate) fn of(error: &CollectError) -> CollectFailure {
        CollectFailure {
            step: error.step(),
            causes: causes(error),
            next_step: Some(error.next_step().to_owned()),
        }
    }

    pub(crate) fn line(&self) -> String {
        match &self.next_step {
            Some(next_step) => recorded_failure_line(&self.causes, next_step),
            None => self.causes.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum RunError {
    Guests(GuestsUnavailable),
    PathUnset(EnvironmentPathUnset),
    SocketsUnplaced(RunSocketsError),
    Interrupts(InterruptsError),
    Uncollected(Uncollected),
    Unjudged(JudgeError),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Guests(_) => f.write_str("cannot load the guests that a run boots"),
            RunError::PathUnset(_) => {
                f.write_str("cannot find a program that the run starts beside its guest")
            }
            RunError::SocketsUnplaced(_) => f.write_str("cannot place the sockets of the run"),
            RunError::Interrupts(error) => error.fmt(f),
            RunError::Uncollected(_) => f.write_str("cannot collect the evidence of the run"),
            RunError::Unjudged(_) => f.write_str("cannot judge the run"),
        }
    }
}

impl Error for RunError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            RunError::Guests(error) => Some(error),
            RunError::PathUnset(error) => Some(error),
            RunError::SocketsUnplaced(error) => Some(error),
            RunError::Interrupts(error) => error.source(),
            RunError::Uncollected(error) => Some(error),
            RunError::Unjudged(error) => Some(error),
        }
    }
}

impl NextStep for RunError {
    fn next_step(&self) -> &'static str {
        match self {
            RunError::Guests(error) => error.next_step(),
            RunError::PathUnset(error) => error.next_step(),
            RunError::SocketsUnplaced(error) => error.next_step(),
            RunError::Interrupts(error) => error.next_step(),
            RunError::Uncollected(error) => error.next_step(),
            RunError::Unjudged(error) => error.next_step(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_failure_ends_its_line_with_its_next_step_where_ran_json_has_one() {
        let failure = CollectFailure::of(&CollectError::NoProbe);
        let next_step = CollectError::NoProbe.next_step();
        assert_eq!(failure.line(), format!("{}. {next_step}", failure.causes));
        let without_next_step = r#"{"step": "no_probe", "causes": "no probe"}"#;
        let before: CollectFailure = serde_json::from_str(without_next_step).unwrap();
        assert_eq!(before.line(), "no probe");
    }

    #[test]
    fn a_recorded_failure_at_a_step_of_another_harness_version_still_reads() {
        let step = |name: &str| {
            let text = format!(r#"{{"step": "{name}", "causes": "c"}}"#);
            serde_json::from_str::<CollectFailure>(&text).unwrap().step
        };
        assert_eq!(
            step("monitor_dir_uncreatable"),
            CollectStep::SocketsUnplaced
        );
        assert_eq!(step("device_socket_invalid"), CollectStep::Unknown);
    }
}
