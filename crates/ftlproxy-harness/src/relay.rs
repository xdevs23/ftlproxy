// SPDX-License-Identifier: GPL-3.0-only

mod error;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::os::fd::OwnedFd;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::SystemTime;

use ftlproxy_core::EngineClass;
use ftlproxy_exec::Source;
use ftlproxy_log::{Event, Expected, Log, Record, Scope, Timing, queue_engines};
use ftlproxy_plan::{Hello, Plan};
use ftlproxy_qemu::SocketPath;
use ftlproxy_residency::ResidencyKind;
use rustix::process::Pid;
use serde::{Deserialize, Serialize};

pub(crate) use self::error::{BackendError, LogsUnreadable};
use crate::child_connection::accept_unless_ended;
use crate::run::RunDir;
use crate::sockets::RunSockets;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Backend {
    pub program: PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug)]
struct BackendInvocation<'a> {
    residency: ResidencyKind,
    executor: &'a Source,
    log_dir: PathBuf,
    delay_hello: Option<PathBuf>,
    held: Option<HeldCalls<'a>>,
}

#[derive(Debug)]
struct HeldCalls<'a> {
    calls: &'a [u32],
    socket: PathBuf,
}

impl BackendInvocation<'_> {
    fn arguments(&self) -> Vec<OsString> {
        let mut arguments: Vec<OsString> = vec![
            "--executor".into(),
            self.executor.to_string().into(),
            "--residency".into(),
            self.residency.to_string().into(),
            "--log-dir".into(),
            self.log_dir.clone().into(),
        ];
        if let Some(socket) = &self.delay_hello {
            arguments.extend(["--delay-hello".into(), socket.clone().into()]);
        }
        if let Some(held) = &self.held {
            for call in held.calls {
                arguments.extend(["--hold-call".into(), call.to_string().into()]);
            }
            arguments.extend(["--hold-socket".into(), held.socket.clone().into()]);
        }
        arguments
    }
}

pub(crate) struct BackendProcess {
    child: Child,
    socket: SocketPath,
    hello_releases: Option<PathBuf>,
    delayed: Option<UnixListener>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RelayEnding {
    Exited(Option<i32>),
    Killed,
}

impl BackendProcess {
    pub(crate) fn start(
        backend: &Backend,
        executor: &Source,
        residency: ResidencyKind,
        dir: RunDir<'_>,
        sockets: &RunSockets,
        hello: Hello,
        delayed: &[u32],
    ) -> Result<BackendProcess, BackendError> {
        let listener = bind(sockets.paths.device.path())?;
        let output =
            File::create(dir.relay_output()).map_err(|source| BackendError::OutputUncreatable {
                file: dir.relay_output(),
                source,
            })?;
        let held = (!delayed.is_empty()).then(|| HeldCalls {
            calls: delayed,
            socket: sockets.paths.delayed_calls.path().to_owned(),
        });
        let delayed = (held.as_ref()).map(|held| bind(&held.socket)).transpose()?;
        let hello_releases =
            (hello == Hello::Delayed).then(|| sockets.paths.hello_releases.path().to_owned());
        let invocation = BackendInvocation {
            residency,
            executor,
            log_dir: dir.relay_log_dir(),
            delay_hello: hello_releases.clone(),
            held,
        };
        let stdout = output
            .try_clone()
            .map_err(|source| BackendError::OutputUnduplicated {
                file: dir.relay_output(),
                source,
            })?;
        let child = Command::new(&backend.program)
            .args(&backend.args)
            .args(invocation.arguments())
            .stdin(Stdio::from(OwnedFd::from(listener)))
            .stdout(stdout)
            .stderr(output)
            .process_group(0)
            .spawn()
            .map_err(|source| BackendError::Unstartable {
                program: backend.program.clone(),
                source,
            })?;
        Ok(BackendProcess {
            child,
            socket: sockets.paths.device.clone(),
            hello_releases,
            delayed,
        })
    }

    pub(crate) fn delayed_calls(&mut self) -> Result<UnixStream, BackendError> {
        let listener = self.delayed.take().ok_or(BackendError::NoDelayedCalls)?;
        accept_unless_ended(&listener, &self.child)
            .map_err(BackendError::DelayedCallsUnconnected)?
            .ok_or(BackendError::EndedBeforeDelayedCalls)
    }

    pub(crate) fn socket(&self) -> &SocketPath {
        &self.socket
    }

    pub(crate) fn pid(&self) -> Pid {
        Pid::from_child(&self.child)
    }

    pub(crate) fn release_hello(&self) -> Result<(), BackendError> {
        let socket = (self.hello_releases.as_ref()).ok_or(BackendError::HelloNotDelayed)?;
        let _sent = UnixDatagram::unbound()
            .and_then(|datagram| datagram.send_to(&[1], socket))
            .map_err(|source| BackendError::HelloUnreleased {
                socket: socket.clone(),
                source,
            })?;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<RelayEnding, BackendError> {
        let status = self.child.wait().map_err(BackendError::Unawaited)?;
        Ok(RelayEnding::Exited(status.code()))
    }

    pub(crate) fn end(mut self) -> Result<RelayEnding, BackendError> {
        self.child.kill().map_err(BackendError::Unkillable)?;
        self.finish()
    }
}

impl Drop for BackendProcess {
    fn drop(&mut self) {
        let _ended_already = self.child.kill();
        let _status = self.child.wait();
    }
}

fn bind(socket: &Path) -> Result<UnixListener, BackendError> {
    UnixListener::bind(socket).map_err(|source| BackendError::SocketUnbound {
        socket: socket.to_owned(),
        source,
    })
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct HostLog {
    pub sessions: BTreeSet<u32>,
    pub missing: BTreeSet<u32>,
    pub devices: Vec<String>,
    pub denied: Vec<Denial>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Denial {
    pub session: u32,
    pub nr: u32,
    pub selector: Option<u32>,
    pub why: String,
}

impl Denial {
    fn of(event: &Event) -> Option<Denial> {
        match event {
            Event::CallDenied {
                session,
                nr,
                selector,
                denied,
            } => Some(Denial {
                session: *session,
                nr: *nr,
                selector: *selector,
                why: denied.clone(),
            }),
            _ => None,
        }
    }
}

pub(crate) fn read_relay_log(relay_log: &Path) -> Result<Vec<Record>, LogsUnreadable> {
    let mut records = Vec::new();
    for path in logs_in_creation_order(relay_log)? {
        records.extend(Log::read(&path).map_err(LogsUnreadable::Log)?);
    }
    Ok(records)
}

pub(crate) fn denials(relay_log: &[Record]) -> Vec<Denial> {
    (relay_log.iter())
        .filter_map(|record| Denial::of(&record.event))
        .collect()
}

pub(crate) struct RunLog {
    pub records: Vec<Record>,
    pub host_log: HostLog,
}

pub(crate) fn read_host_log(
    relay_log: &[Record],
    host_log: &Path,
    since: SystemTime,
) -> Result<RunLog, LogsUnreadable> {
    let sessions = relay_sessions(relay_log);
    let mut records = Vec::new();
    for path in logs_in_creation_order(host_log)? {
        let modified = fs::metadata(&path).and_then(|metadata| metadata.modified());
        let modified = modified.map_err(|source| LogsUnreadable::ModifiedTime {
            log: path.clone(),
            source,
        })?;
        if modified >= since {
            let log = Log::read(&path).map_err(LogsUnreadable::Log)?;
            records.extend(host_log_records_of_sessions(log, &sessions));
        }
    }
    let host_log = HostLog::of(sessions, &records);
    Ok(RunLog { records, host_log })
}

fn relay_sessions(relay_log: &[Record]) -> BTreeSet<u32> {
    (relay_log.iter())
        .filter_map(|record| match record.event {
            Event::SessionOpened { session } => Some(session),
            _ => None,
        })
        .collect()
}

fn host_log_records_of_sessions(records: Vec<Record>, sessions: &BTreeSet<u32>) -> Vec<Record> {
    let session = |record: &Record| record.event.session();
    let ours = |record: &Record| session(record).is_some_and(|id| sessions.contains(&id));
    let (Some(first), Some(last)) = (
        records.iter().position(ours),
        records.iter().rposition(ours),
    ) else {
        return Vec::new();
    };
    records
        .into_iter()
        .enumerate()
        .filter(|(index, record)| match index {
            index if *index < first => matches!(record.event, Event::Serving { .. }),
            index if *index <= last => session(record).is_none() || ours(record),
            _ => false,
        })
        .map(|(_, record)| record)
        .collect()
}

impl HostLog {
    fn of(sessions: BTreeSet<u32>, records: &[Record]) -> HostLog {
        let mut opened = BTreeSet::new();
        let mut devices = Vec::new();
        let mut denied = Vec::new();
        for record in records {
            match &record.event {
                Event::Serving { device, .. } => devices.push(device.clone()),
                Event::SessionOpened { session } => {
                    let _newly_opened = opened.insert(*session);
                }
                event => denied.extend(Denial::of(event)),
            }
        }
        HostLog {
            missing: sessions.difference(&opened).copied().collect(),
            sessions,
            devices,
            denied,
        }
    }
}

pub(crate) fn missing_events(relay_log: &[Record], plan: &Plan) -> Vec<Expected> {
    (plan.required_relay_events())
        .flat_map(|expected| missing_in_order(relay_log, expected))
        .collect()
}

fn missing_in_order(relay_log: &[Record], expected: &[Expected]) -> Vec<Expected> {
    if expected.is_empty() {
        return Vec::new();
    }
    let mut sessions = BTreeMap::<u32, Vec<&Event>>::new();
    let in_order = relay_log
        .iter()
        .filter(|record| record.event.timing() == Timing::InOrder);
    for record in in_order {
        match record.event.scope() {
            Scope::Session(session) => sessions.entry(session).or_default().push(&record.event),
            Scope::Device => {
                for events in sessions.values_mut() {
                    events.push(&record.event);
                }
            }
            Scope::Program => {}
        }
    }
    let shown = |events: &[&Event], engines: &[Option<EngineClass>]| {
        let pairs = expected.iter().zip(events.iter().zip(engines));
        pairs
            .take_while(|(expected, (event, engine))| expected.matches(event, **engine))
            .count()
    };
    let longest = sessions
        .values()
        .flat_map(|events| {
            let engines = queue_engines(events.iter().copied());
            (0..events.len()).map(move |start| shown(&events[start..], &engines[start..]))
        })
        .max()
        .unwrap_or(0);
    expected[longest..].to_vec()
}

fn logs_in_creation_order(dir: &Path) -> Result<Vec<PathBuf>, LogsUnreadable> {
    let unreadable = |source| LogsUnreadable::Dir {
        dir: dir.to_owned(),
        source,
    };
    let mut logs = Vec::new();
    for entry in fs::read_dir(dir).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            logs.push(path);
        }
    }
    logs.sort();
    Ok(logs)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use ftlproxy_log::{
        BusyCounter, BusyUnit, BusyValue, CallQueue, CountedClass, CountedEngine, EngineCounters,
        ObjectBytes, RegionStep, Requested,
    };
    use time::OffsetDateTime;

    use super::*;
    use crate::engines::{EngineActivity, EngineTotal, HostService, totals, uncounted};

    #[test]
    fn a_backend_to_which_no_guest_connected_ends_once_the_run_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let sockets = RunSockets::create_in(dir.path()).unwrap();
        let backend_that_waits_for_good = Backend {
            program: "sh".into(),
            args: vec!["-c".into(), "exec tail -f /dev/null".into(), "sh".into()],
        };
        let started = BackendProcess::start(
            &backend_that_waits_for_good,
            &Source::Snapshot(dir.path().join("snapshot.json")),
            ResidencyKind::Mirrored,
            RunDir(dir.path()),
            &sockets,
            Hello::Answered,
            &[],
        )
        .unwrap();
        assert_eq!(started.end().unwrap(), RelayEnding::Exited(None));
    }

    fn write_log(dir: &Path, name: &str, events: &[Event]) {
        fs::create_dir_all(dir).unwrap();
        let lines: Vec<String> = events
            .iter()
            .map(|event| {
                let record = Record {
                    time: OffsetDateTime::UNIX_EPOCH,
                    event: event.clone(),
                };
                serde_json::to_string(&record).unwrap()
            })
            .collect();
        fs::write(dir.join(name), lines.join("\n")).unwrap();
    }

    fn opened(session: u32) -> Event {
        Event::SessionOpened { session }
    }

    fn refused(peer: &str) -> Event {
        Event::PeerRefused { peer: peer.into() }
    }

    fn serving(device: &str) -> Event {
        Event::Serving {
            version: 1,
            render: "/dev/dri/renderD128".into(),
            device: device.into(),
            listener: "vsock:9000".into(),
        }
    }

    #[test]
    fn a_backend_gets_the_arguments_of_the_contract_that_a_run_needs() {
        let executor: Source = "node:/dev/dri/renderD128".parse().unwrap();
        let plain = BackendInvocation {
            residency: ResidencyKind::Mirrored,
            executor: &executor,
            log_dir: "/run/relay".into(),
            delay_hello: None,
            held: None,
        };
        let arguments = |invocation: &BackendInvocation<'_>| {
            let arguments = invocation.arguments().into_iter();
            arguments
                .map(|argument| argument.into_string().unwrap())
                .collect::<Vec<_>>()
        };
        let base = [
            "--executor",
            "node:/dev/dri/renderD128",
            "--residency",
            "mirrored",
            "--log-dir",
            "/run/relay",
        ];
        assert_eq!(arguments(&plain), base);
        let full = BackendInvocation {
            delay_hello: Some("/s/hello.sock".into()),
            held: Some(HeldCalls {
                calls: &[0x45, 0x49],
                socket: "/s/delayed.sock".into(),
            }),
            ..plain
        };
        let tail = [
            "--delay-hello",
            "/s/hello.sock",
            "--hold-call",
            "69",
            "--hold-call",
            "73",
            "--hold-socket",
            "/s/delayed.sock",
        ];
        assert_eq!(arguments(&full), [&base[..], &tail[..]].concat());
    }

    #[test]
    fn the_host_log_of_a_run_has_its_sessions_and_the_lines_between_them() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, host) = (dir.path().join("relay"), dir.path().join("host"));
        write_log(
            &relay,
            "ftlproxy-relay-1-1.jsonl",
            &[opened(3), opened(4), opened(6)],
        );
        let since = SystemTime::now() - Duration::from_secs(1);
        let closed = Event::SessionClosed { session: 4 };
        let denied = |session| Event::CallDenied {
            session,
            nr: 0x45,
            selector: None,
            denied: "the call breaks a rule".into(),
        };
        write_log(
            &host,
            "ftlproxy-hostd-1-1.jsonl",
            &[
                serving("0000:09:00.0"),
                refused("before"),
                opened(3),
                opened(5),
                denied(5),
                refused("between"),
                opened(4),
                denied(4),
                closed.clone(),
                refused("after"),
            ],
        );
        write_log(
            &host,
            "ftlproxy-hostd-2-2.jsonl",
            &[serving("0000:0a:00.0"), opened(5)],
        );
        let found = read_host_log(&read_relay_log(&relay).unwrap(), &host, since).unwrap();
        let events: Vec<Event> = found
            .records
            .into_iter()
            .map(|record| record.event)
            .collect();
        assert_eq!(
            events,
            [
                serving("0000:09:00.0"),
                opened(3),
                refused("between"),
                opened(4),
                denied(4),
                closed
            ]
        );
        assert_eq!(
            found.host_log,
            HostLog {
                sessions: [3, 4, 6].into(),
                missing: [6].into(),
                devices: vec!["0000:09:00.0".into()],
                denied: vec![Denial {
                    session: 4,
                    nr: 0x45,
                    selector: None,
                    why: "the call breaks a rule".into(),
                }],
            }
        );
    }

    #[test]
    fn the_relay_log_shows_the_events_of_a_plan_as_consecutive_records_of_one_session() {
        let dir = tempfile::tempdir().unwrap();
        let page = |object, offset| ObjectBytes {
            object,
            offset,
            len: 4096,
        };
        let write = |session, bytes| Event::Request {
            session,
            request: Requested::Write { bytes: vec![bytes] },
            errno: None,
            replied: None,
            micros: 1,
        };
        let call = |session, errno| Event::Call {
            session,
            nr: 0x45,
            selector: None,
            errno,
            micros: 1,
            queue: None,
        };
        let failed = Some(22);
        write_log(
            dir.path(),
            "ftlproxy-relay-1-1.jsonl",
            &[
                write(3, page(1, 4096)),
                write(4, page(1, 0)),
                call(3, None),
                write(4, page(1, 0)),
                write(4, page(1, 4096)),
                call(4, failed),
            ],
        );
        let written = |offset| {
            Expected::Request(Requested::Write {
                bytes: vec![page(1, offset)],
            })
        };
        let bind = Expected::Call {
            nr: 0x45,
            engine: None,
        };
        let in_order = [written(4096), bind.clone()];
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &in_order),
            []
        );
        let reversed = [bind.clone(), written(4096)];
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &reversed),
            [written(4096)]
        );
        let with_another_page = [written(0), written(4096), bind.clone()];
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &with_another_page),
            [bind],
            "a failed call is not the expected one"
        );
    }

    #[test]
    fn the_steps_of_the_region_between_the_events_of_a_plan_keep_them_consecutive() {
        let dir = tempfile::tempdir().unwrap();
        let call = |nr| Event::Call {
            session: 3,
            nr,
            selector: None,
            errno: None,
            micros: 1,
            queue: None,
        };
        let released = Event::Region {
            session: 3,
            object: 1,
            step: RegionStep::Release,
        };
        write_log(
            dir.path(),
            "ftlproxy-relay-1-1.jsonl",
            &[call(0x41), released, call(0x09)],
        );
        let expected = [0x41, 0x09].map(|nr| Expected::Call { nr, engine: None });
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &expected),
            []
        );
    }

    #[test]
    fn the_events_of_a_plan_and_of_each_step_are_found_apart() {
        let dir = tempfile::tempdir().unwrap();
        let call = |session, nr| Event::Call {
            session,
            nr,
            selector: None,
            errno: None,
            micros: 1,
            queue: None,
        };
        write_log(
            dir.path(),
            "ftlproxy-relay-1-1.jsonl",
            &[call(3, 0x41), call(4, 0x49)],
        );
        let plan = Plan::parse(
            r#"
            drivers = ["stub"]

            [[relay_log]]
            event = "call"
            nr = 0x41

            [[step]]
            name = "exec"
            action = "transport_device"
            relay_log = [{ event = "call", nr = 0x49 }]

            [[step]]
            name = "bind"
            action = "transport_device"
            relay_log = [{ event = "call", nr = 0x45 }]
            "#,
        )
        .unwrap();
        assert_eq!(
            missing_events(&read_relay_log(dir.path()).unwrap(), &plan),
            [Expected::Call {
                nr: 0x45,
                engine: None,
            }]
        );
    }

    #[test]
    fn a_session_that_ends_after_its_frontend_does_not_end_right_after_its_requests() {
        let dir = tempfile::tempdir().unwrap();
        let call = |session| Event::Call {
            session,
            nr: 0x45,
            selector: None,
            errno: None,
            micros: 1,
            queue: None,
        };
        let closed = |session| Event::SessionClosed { session };
        write_log(
            dir.path(),
            "ftlproxy-relay-1-1.jsonl",
            &[call(3), call(4), closed(3), Event::FrontendGone, closed(4)],
        );
        let ended = [
            Expected::Call {
                nr: 0x45,
                engine: None,
            },
            Expected::SessionClosed,
        ];
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &ended),
            []
        );
        write_log(
            dir.path(),
            "ftlproxy-relay-1-1.jsonl",
            &[call(4), Event::FrontendGone, closed(4)],
        );
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &ended),
            [Expected::SessionClosed]
        );
    }

    #[test]
    fn an_expected_call_on_an_engine_is_found_on_a_queue_that_its_session_created() {
        let dir = tempfile::tempdir().unwrap();
        let call = |session, nr, queue| Event::Call {
            session,
            nr,
            selector: None,
            errno: None,
            micros: 1,
            queue: Some(queue),
        };
        let created = CallQueue::Created {
            id: 1,
            engine: EngineClass::VideoDecode,
        };
        let submitted = CallQueue::Submitted { id: 1 };
        write_log(
            dir.path(),
            "ftlproxy-relay-1-1.jsonl",
            &[call(3, 0x46, created), call(4, 0x49, submitted)],
        );
        let on_video = [Expected::Call {
            nr: 0x49,
            engine: Some(EngineClass::VideoDecode),
        }];
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &on_video),
            on_video
        );
        write_log(
            dir.path(),
            "ftlproxy-relay-1-1.jsonl",
            &[call(3, 0x46, created), call(3, 0x49, submitted)],
        );
        assert_eq!(
            missing_in_order(&read_relay_log(dir.path()).unwrap(), &on_video),
            []
        );
    }

    #[test]
    fn the_engine_work_counts_each_session_once_from_the_log_that_has_its_counters() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, host) = (dir.path().join("relay"), dir.path().join("host"));
        let video = CountedEngine::Class(CountedClass::try_from(EngineClass::VideoDecode).unwrap());
        let counted = |session, busy| Event::EngineBusy {
            session,
            counters: EngineCounters::Read {
                counters: vec![BusyCounter {
                    engine: video.clone(),
                    unit: BusyUnit::Cycles,
                    value: BusyValue::Counted(busy),
                }],
            },
        };
        write_log(
            &relay,
            "ftlproxy-relay-1-1.jsonl",
            &[opened(3), opened(4), counted(3, 5)],
        );
        write_log(
            &host,
            "ftlproxy-hostd-1-1.jsonl",
            &[serving("0000:09:00.0"), opened(3), opened(4), counted(4, 7)],
        );
        let since = SystemTime::now() - Duration::from_secs(1);
        let relay_log = read_relay_log(&relay).unwrap();
        let run_log = read_host_log(&relay_log, &host, since).unwrap();
        let activity = EngineActivity::of(&relay_log, HostService::Read(&run_log.records));
        assert_eq!(
            totals(&activity.sessions),
            [EngineTotal {
                engine: video,
                unit: BusyUnit::Cycles,
                busy: 12,
            }]
        );
        assert_eq!(uncounted(&activity.sessions), []);
    }

    #[test]
    fn host_logs_from_before_the_run_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let (relay, host) = (dir.path().join("relay"), dir.path().join("host"));
        write_log(&relay, "ftlproxy-relay-1-1.jsonl", &[opened(3)]);
        write_log(&host, "ftlproxy-hostd-1-1.jsonl", &[opened(3)]);
        let since = SystemTime::now() + Duration::from_secs(60);
        let found = read_host_log(&read_relay_log(&relay).unwrap(), &host, since).unwrap();
        assert_eq!(found.records, []);
        assert_eq!(found.host_log.missing, [3].into());
    }
}
