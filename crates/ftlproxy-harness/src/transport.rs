// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};

use ftlproxy_exec::Source;
use ftlproxy_plan::{Hello, Plan, UnlistedDriver};
use ftlproxy_qemu::SocketPath;
use ftlproxy_report::NextStep;
use rustix::process::Pid;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::relay::{Backend, BackendError, BackendProcess, RelayEnding};

pub(crate) struct Transport<'a> {
    pub executor: &'a Source,
    pub probe: &'a Path,
    pub relay: Relay,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub(crate) enum Relay {
    Spawned {
        backend: Backend,
    },
    External {
        #[serde(
            serialize_with = "serialize_socket",
            deserialize_with = "deserialize_socket"
        )]
        socket: SocketPath,
    },
}

fn serialize_socket<S: Serializer>(socket: &SocketPath, serializer: S) -> Result<S::Ok, S::Error> {
    socket.path().serialize(serializer)
}

fn deserialize_socket<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SocketPath, D::Error> {
    SocketPath::new(PathBuf::deserialize(deserializer)?).map_err(D::Error::custom)
}

pub(crate) enum ServingRelay {
    Spawned(BackendProcess),
    External(SocketPath),
}

impl ServingRelay {
    pub(crate) fn socket(&self) -> &SocketPath {
        match self {
            ServingRelay::Spawned(backend) => backend.socket(),
            ServingRelay::External(socket) => socket,
        }
    }

    pub(crate) fn spawned_pid(&self) -> Option<Pid> {
        match self {
            ServingRelay::Spawned(backend) => Some(backend.pid()),
            ServingRelay::External(_) => None,
        }
    }

    pub(crate) fn finish(self) -> Result<RelayObservation, BackendError> {
        match self {
            ServingRelay::Spawned(backend) => backend.finish().map(RelayObservation::Spawned),
            ServingRelay::External(_) => Ok(RelayObservation::External),
        }
    }

    pub(crate) fn end(self) -> Result<RelayObservation, BackendError> {
        match self {
            ServingRelay::Spawned(backend) => backend.end().map(RelayObservation::Spawned),
            ServingRelay::External(_) => Ok(RelayObservation::External),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RelayObservation {
    Spawned(RelayEnding),
    External,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RelayObservationAsWritten {
    Observed(RelayObservation),
    BeforeExternalRelays(RelayEnding),
}

pub(crate) fn read_relay_observation<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<RelayObservation>, D::Error> {
    let written = Option::<RelayObservationAsWritten>::deserialize(deserializer)?;
    Ok(written.map(|written| match written {
        RelayObservationAsWritten::Observed(observation) => observation,
        RelayObservationAsWritten::BeforeExternalRelays(ending) => {
            RelayObservation::Spawned(ending)
        }
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoSpawnedRelay {
    NoExecutor,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpawnedRelayNeed {
    RelayEvents,
    BusyEngines,
    DelayedHello,
    AroundCalls,
}

impl SpawnedRelayNeed {
    fn first_of(plan: &Plan) -> Option<SpawnedRelayNeed> {
        [
            (plan.requires_relay_events(), SpawnedRelayNeed::RelayEvents),
            (plan.requires_busy_engines(), SpawnedRelayNeed::BusyEngines),
            (plan.hello == Hello::Delayed, SpawnedRelayNeed::DelayedHello),
            (!plan.around_calls.is_empty(), SpawnedRelayNeed::AroundCalls),
        ]
        .into_iter()
        .find_map(|(needed, need)| needed.then_some(need))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PlanNeedUnmet {
    UnlistedDriver(UnlistedDriver),
    SpawnedRelay {
        need: SpawnedRelayNeed,
        missing: NoSpawnedRelay,
    },
    BusyTimeUncounted {
        executor: Source,
    },
    HostLogUnread {
        executor: Source,
    },
}

impl fmt::Display for PlanNeedUnmet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanNeedUnmet::UnlistedDriver(unlisted) => unlisted.fmt(f),
            PlanNeedUnmet::SpawnedRelay { need, missing } => {
                let need = match need {
                    SpawnedRelayNeed::RelayEvents => "the plan requires events in the relay log",
                    SpawnedRelayNeed::BusyEngines => {
                        "the plan requires engine classes to be busy, whose busy time the \
                         harness finds through the relay log"
                    }
                    SpawnedRelayNeed::DelayedHello => {
                        "the plan delays Hello, whose replies the harness releases through the \
                         relay"
                    }
                    SpawnedRelayNeed::AroundCalls => {
                        "the plan acts on the VM around calls, which the relay delays for the \
                         harness"
                    }
                };
                let relay = match missing {
                    NoSpawnedRelay::NoExecutor => "a run without an executor has no relay",
                    NoSpawnedRelay::External => {
                        "the harness neither starts nor reads the relay on --relay-socket"
                    }
                };
                write!(f, "{need}, and {relay}")
            }
            PlanNeedUnmet::BusyTimeUncounted { executor } => write!(
                f,
                "a plan that requires engine classes to be busy needs an executor that records the \
                 busy time of its sessions, which {executor} does not"
            ),
            PlanNeedUnmet::HostLogUnread { executor } => write!(
                f,
                "a plan that requires engine classes to be busy needs --host-log with the log \
                 directory of the host service at {executor}, which records the busy time of its \
                 sessions"
            ),
        }
    }
}

impl Error for PlanNeedUnmet {}

impl NextStep for PlanNeedUnmet {
    fn next_step(&self) -> &'static str {
        match self {
            PlanNeedUnmet::UnlistedDriver(_) => {
                "run the plan on an executor whose device has one of the DRM drivers that the plan lists"
            }
            PlanNeedUnmet::SpawnedRelay {
                missing: NoSpawnedRelay::NoExecutor,
                ..
            } => "give the run an executor",
            PlanNeedUnmet::SpawnedRelay {
                missing: NoSpawnedRelay::External,
                ..
            } => "run the plan without --relay-socket",
            PlanNeedUnmet::BusyTimeUncounted { .. } => {
                "use the executor node:<render node>, or the host service with --host-log and the --log-dir of ftlproxy-hostd"
            }
            PlanNeedUnmet::HostLogUnread { .. } => {
                "give the run --host-log with the --log-dir of ftlproxy-hostd"
            }
        }
    }
}

pub(crate) fn check_plan(
    transport: Option<&Transport<'_>>,
    host_log: Option<&Path>,
    plan: &Plan,
) -> Result<(), PlanNeedUnmet> {
    if let Some(identity) = &plan.identity {
        (plan.check_driver(&identity.driver)).map_err(PlanNeedUnmet::UnlistedDriver)?;
    }
    let missing = match transport {
        Some(Transport {
            executor,
            relay: Relay::Spawned { .. },
            ..
        }) => return check_busy_time(executor, host_log, plan),
        Some(Transport {
            relay: Relay::External { .. },
            ..
        }) => NoSpawnedRelay::External,
        None => NoSpawnedRelay::NoExecutor,
    };
    match SpawnedRelayNeed::first_of(plan) {
        Some(need) => Err(PlanNeedUnmet::SpawnedRelay { need, missing }),
        None => Ok(()),
    }
}

fn check_busy_time(
    executor: &Source,
    host_log: Option<&Path>,
    plan: &Plan,
) -> Result<(), PlanNeedUnmet> {
    if !plan.requires_busy_engines() {
        return Ok(());
    }
    match (executor, host_log) {
        (Source::Node(_), _) | (Source::Remote(_), Some(_)) => Ok(()),
        (Source::Remote(_), None) => Err(PlanNeedUnmet::HostLogUnread {
            executor: executor.clone(),
        }),
        (Source::Snapshot(_) | Source::Emulated(_), _) => Err(PlanNeedUnmet::BusyTimeUncounted {
            executor: executor.clone(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(header: &str, step: &str) -> Plan {
        Plan::parse(&format!(
            "drivers = [\"stub\"]\n{header}\n\n[[step]]\nname = \"a\"\naction = \"transport_device\"\n{step}\n"
        ))
        .unwrap()
    }

    fn relay(external: bool) -> Relay {
        if external {
            let socket = SocketPath::new("/run/ftlproxy/relay.sock".into()).unwrap();
            Relay::External { socket }
        } else {
            let program = "ftlproxy-test-relay".into();
            Relay::Spawned {
                backend: Backend {
                    program,
                    args: Vec::new(),
                },
            }
        }
    }

    fn check(
        executor: Option<&str>,
        external: bool,
        host_log: Option<&Path>,
        plan: &Plan,
    ) -> Result<(), PlanNeedUnmet> {
        let executor: Option<Source> = executor.map(|executor| executor.parse().unwrap());
        let transport = executor.as_ref().map(|executor| Transport {
            executor,
            probe: Path::new("ftlproxy-probe"),
            relay: relay(external),
        });
        check_plan(transport.as_ref(), host_log, plan)
    }

    const EVENTS: &str = r#"relay_log = [{ event = "call", nr = 0x49 }]"#;
    const ENGINES: &str = r#"busy_engines = ["video_decode"]"#;
    const AROUND: &str = "[[around_call]]\ncall = 0x49\nvm = \"stop_and_continue\"";

    #[test]
    fn a_run_without_a_relay_that_the_harness_starts_refuses_each_plan_that_needs_one() {
        let needs = [
            (plan(EVENTS, ""), SpawnedRelayNeed::RelayEvents),
            (plan("", EVENTS), SpawnedRelayNeed::RelayEvents),
            (plan(ENGINES, ""), SpawnedRelayNeed::BusyEngines),
            (plan("", ENGINES), SpawnedRelayNeed::BusyEngines),
            (
                plan("hello = \"delayed\"", ""),
                SpawnedRelayNeed::DelayedHello,
            ),
            (plan(AROUND, ""), SpawnedRelayNeed::AroundCalls),
        ];
        let runs = [
            (None, false, NoSpawnedRelay::NoExecutor),
            (Some("snapshot:s.json"), true, NoSpawnedRelay::External),
            (
                Some("node:/dev/dri/renderD128"),
                true,
                NoSpawnedRelay::External,
            ),
        ];
        for (executor, external, missing) in runs {
            assert_eq!(check(executor, external, None, &plan("", "")), Ok(()));
            for (plan, need) in &needs {
                let refused = Err(PlanNeedUnmet::SpawnedRelay {
                    need: *need,
                    missing,
                });
                assert_eq!(check(executor, external, None, plan), refused, "{need:?}");
            }
        }
    }

    #[test]
    fn a_run_with_a_relay_that_the_harness_starts_runs_a_plan_that_steers_it_or_reads_its_log() {
        for plan in [
            plan(EVENTS, ""),
            plan("hello = \"delayed\"", ""),
            plan(AROUND, ""),
        ] {
            assert_eq!(check(Some("snapshot:s.json"), false, None, &plan), Ok(()));
        }
    }

    #[test]
    fn a_plan_that_requires_busy_engines_needs_a_run_that_reads_the_counters_of_its_sessions() {
        let host_log = Path::new("/var/log/ftlproxy-hostd");
        for (executor, host_log, refused) in [
            ("vsock:2:22598", None, true),
            ("tcp:127.0.0.1:22598", None, true),
            ("snapshot:snapshot.json", None, true),
            ("emulated:snapshot.json", None, true),
            ("vsock:2:22598", Some(host_log), false),
            ("node:/dev/dri/renderD128", None, false),
        ] {
            for requiring in [plan(ENGINES, ""), plan("", ENGINES)] {
                let checked = check(Some(executor), false, host_log, &requiring);
                assert_eq!(checked.is_err(), refused, "{executor}, {host_log:?}");
            }
            assert_eq!(
                check(Some(executor), false, host_log, &plan("", "")),
                Ok(())
            );
        }
        let refusal = check(Some("vsock:2:22598"), false, None, &plan(ENGINES, ""));
        assert!(refusal.unwrap_err().to_string().contains("--host-log"));
    }

    #[test]
    fn the_end_of_a_relay_that_something_else_serves_stays_unseen() {
        let socket = SocketPath::new("/run/r.sock".into()).unwrap();
        assert_eq!(ServingRelay::External(socket).spawned_pid(), None);
    }
}
