// SPDX-License-Identifier: GPL-3.0-only

mod dir;
mod error;
mod executor;
#[cfg(test)]
mod fixtures;
mod guest;
mod inputs;
mod plan;
mod setup;
#[cfg(test)]
mod tests;
mod transport;

use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

use ftlproxy_exec::Source;
use ftlproxy_plan::{Plan, Record};
use ftlproxy_qemu::{Ram, SocketPath, TransportDevice};
use ftlproxy_report::NextStep;
use ftlproxy_residency::ResidencyKind;

pub(crate) use self::dir::{RunDir, write_run_file};
pub(crate) use self::error::{CollectError, CollectFailure, RunError};
use self::executor::{describe, reference_queries};
pub(crate) use self::inputs::Inputs;
use self::plan::{releases_hello, skip};
pub(crate) use self::setup::{GuestSettings, Setup};
use self::transport::serve;
use crate::around::AroundCalls;
use crate::batch::{PlanWithoutEvidence, command_outcome};
use crate::booted::BootedGuest;
use crate::console::{GuestObservation, Outcome, Skipped};
use crate::evidence::{sha256, write_json};
use crate::guests::{Guests, Tools, probe_from_environment, test_relay_from_environment};
use crate::interrupts::{Blocked, Interrupt, PendingInterrupts, while_blocked};
use crate::judge::{self, Collected, HostLogSource, VerdictDir};
use crate::sockets::{RunSockets, create_temporary_parent};
use crate::transport::{ServingRelay, Transport, check_plan};

#[derive(clap::Args)]
pub(crate) struct Run {
    #[command(flatten)]
    pub setup: Setup,
    /// The module that a test guest loads. A NixOS system carries its module, so a run of one has
    /// none.
    #[arg(long)]
    pub module: Option<PathBuf>,
    /// The plan that the guest runs, without the steps whose requirements the run does not meet.
    /// Its file name without the extension is the name of the run.
    #[arg(long)]
    pub plan: PathBuf,
    /// The log directory of the host service of the executor, whose lines of the sessions of the
    /// run go into the evidence. Only a run with an executor has one.
    #[arg(long)]
    pub host_log: Option<PathBuf>,
    /// The socket on which something else, such as a socket unit of systemd, serves the transport
    /// device with the executor of the run. The harness then starts no backend and reads no relay
    /// log, and fails for a plan that needs either. Only a run with an executor has one.
    #[arg(
        long,
        conflicts_with = "host_log",
        value_parser = |text: &str| SocketPath::new(text.into())
    )]
    pub relay_socket: Option<SocketPath>,
    /// The directory that receives the run directory.
    #[arg(long)]
    pub evidence: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Uncollected {
    pub dir: Option<PathBuf>,
    pub error: Box<CollectError>,
}

impl fmt::Display for Uncollected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.dir {
            Some(dir) => write!(f, "the run in {} failed", dir.display()),
            None => f.write_str("the run failed before it created its run directory"),
        }
    }
}

impl Error for Uncollected {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.error)
    }
}

impl NextStep for Uncollected {
    fn next_step(&self) -> &'static str {
        self.error.next_step()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CollectOutcome {
    Collected(PathBuf),
    NotBootedAfterInterrupt { dir: Option<PathBuf> },
}

struct Prepared<'a> {
    guest: BootedGuest<'a>,
    transport: Option<Transport<'a>>,
    host_log: Option<PathBuf>,
    plan_text: String,
    plan: Plan,
    snapshot_sha256: Option<String>,
    skipped: Vec<Skipped>,
}

impl Run {
    pub(crate) fn run(&self) -> Result<Outcome, RunError> {
        let (_manifest, guests) = Guests::from_environment().map_err(RunError::Guests)?;
        let executor = self.setup.executor.as_ref();
        let starts_relay = executor.is_some() && self.relay_socket.is_none();
        let tools = Tools {
            guests,
            probe: (executor.map(|_| probe_from_environment()).transpose())
                .map_err(RunError::PathUnset)?,
            test_relay: (starts_relay.then(test_relay_from_environment).transpose())
                .map_err(RunError::PathUnset)?,
        };
        let socket_parent = create_temporary_parent().map_err(RunError::SocketsUnplaced)?;
        let Blocked {
            work: collected,
            interrupt,
        } = while_blocked(|interrupts| self.collect(&tools, socket_parent.path(), interrupts))
            .map_err(RunError::Interrupts)?;
        match collected.map_err(RunError::Uncollected)? {
            CollectOutcome::Collected(dir) => {
                let judgement =
                    judge::judge(RunDir(&dir), VerdictDir(&dir)).map_err(RunError::Unjudged)?;
                print!("{}", judgement.outcome_lines("", dir.display()));
                let outcome = command_outcome(judgement.outcome, interrupt);
                if let Some(Interrupt) = interrupt {
                    let plan = self.plan.display();
                    println!("{outcome}: {plan}: a person interrupted the run");
                }
                Ok(outcome)
            }
            CollectOutcome::NotBootedAfterInterrupt { dir } => {
                let outcome = PlanWithoutEvidence::NotRunAfterInterrupt.outcome();
                let plan = self.plan.display();
                let reason = "no guest booted, since a person interrupted the run";
                match dir {
                    Some(dir) => println!("{outcome}: {plan}, in {}: {reason}", dir.display()),
                    None => println!("{outcome}: {plan}: {reason}"),
                }
                Ok(outcome)
            }
        }
    }

    pub(crate) fn collect(
        &self,
        tools: &Tools,
        socket_parent: &Path,
        interrupts: &PendingInterrupts,
    ) -> Result<CollectOutcome, Uncollected> {
        let before_dir = |error| Uncollected {
            dir: None,
            error: Box::new(error),
        };
        if interrupts
            .arrived()
            .map_err(|error| before_dir(CollectError::Interrupts(error)))?
        {
            return Ok(CollectOutcome::NotBootedAfterInterrupt { dir: None });
        }
        let prepared = self.prepare(tools).map_err(before_dir)?;
        let dir = self.create_run_dir().map_err(before_dir)?;
        let qemu = &tools.guests.qemu;
        (self.collect_into(RunDir(&dir), qemu, prepared, socket_parent, interrupts)).map_err(
            |error| Uncollected {
                dir: Some(dir),
                error: Box::new(error),
            },
        )
    }

    fn prepare<'a>(&'a self, tools: &'a Tools) -> Result<Prepared<'a>, CollectError> {
        let setup = &self.setup;
        let host_log = self.host_log_dir()?;
        let guest = self.booted_guest(&tools.guests)?;
        let transport = self.transport(tools)?;
        let (plan_text, mut plan) = self.read_plan()?;
        if setup.residency == ResidencyKind::Direct {
            plan.use_direct_relay_logs();
        }
        let snapshot_sha256 = (setup.executor.as_ref().and_then(Source::file))
            .map(|file| {
                fs::read(file).map_err(|source| CollectError::SnapshotUnreadable {
                    snapshot: file.to_owned(),
                    source,
                })
            })
            .transpose()?
            .map(|snapshot| sha256(&snapshot));
        let satisfied = match &setup.executor {
            Some(executor) => {
                let (identity, satisfied) = describe(executor)?;
                plan.identity = Some(identity);
                satisfied
            }
            None => Vec::new(),
        };
        let skipped = skip(&mut plan, &satisfied);
        check_plan(transport.as_ref(), host_log.as_deref(), &plan).map_err(|source| {
            CollectError::PlanNeedUnmet {
                plan: self.plan.clone(),
                source,
            }
        })?;
        Ok(Prepared {
            guest,
            transport,
            host_log,
            plan_text,
            plan,
            snapshot_sha256,
            skipped,
        })
    }

    fn host_log_dir(&self) -> Result<Option<PathBuf>, CollectError> {
        match (&self.setup.executor, &self.host_log) {
            (None, Some(_)) => Err(CollectError::HostLogWithoutExecutor),
            (Some(_), Some(host_log)) => fs::canonicalize(host_log).map(Some).map_err(|source| {
                CollectError::HostLogUnresolvable {
                    dir: host_log.clone(),
                    source,
                }
            }),
            (_, None) => Ok(None),
        }
    }

    fn collect_into(
        &self,
        dir: RunDir<'_>,
        qemu: &Path,
        prepared: Prepared<'_>,
        socket_parent: &Path,
        interrupts: &PendingInterrupts,
    ) -> Result<CollectOutcome, CollectError> {
        let setup = &self.setup;
        let Prepared {
            guest,
            transport,
            host_log,
            plan_text,
            plan,
            snapshot_sha256,
            skipped,
        } = prepared;
        let guest_plan = plan
            .to_toml()
            .map_err(CollectError::GuestPlanUnserializable)?;
        guest.fill_share_in(dir)?;
        write_run_file(&dir.guest_plan(), &guest_plan)?;
        if let Some(transport) = &transport {
            reference_queries(transport.probe, transport.executor, &dir.queries())?;
        }
        write_json(
            &dir.inputs(),
            &Inputs {
                plan_sha256: sha256(plan_text.as_bytes()),
                arguments: setup.guest.arguments.clone(),
                guest_plan_sha256: sha256(guest_plan.as_bytes()),
                kernel_name: setup.kernel.clone(),
                kernel: guest.kernel().clone(),
                guest: guest.inputs(setup.guest.closure.clone()),
                qemu: qemu.to_owned(),
                memory_mib: setup.guest.memory,
                cpus: setup.guest.cpus,
                residency: setup.residency,
                executor: setup.executor.as_ref().map(ToString::to_string),
                snapshot_sha256,
                relay: transport.as_ref().map(|transport| transport.relay.clone()),
                probe: transport
                    .as_ref()
                    .map(|transport| transport.probe.to_owned()),
            },
        )
        .map_err(CollectError::InputsUnwritable)?;

        let (started, since) = (Instant::now(), SystemTime::now());
        let sockets =
            RunSockets::create_in(socket_parent).map_err(CollectError::SocketsUnplaced)?;
        let (serving, around) = match &transport {
            Some(transport) => {
                let (serving, around) = serve(transport, setup.residency, &plan, dir, &sockets)?;
                (Some(serving), around)
            }
            None => (None, None),
        };
        let command = self.qemu_command(qemu, &guest, dir, &sockets, serving.as_ref())?;
        if interrupts.arrived().map_err(CollectError::Interrupts)? {
            let _no_guest_used_the_relay = (serving.map(ServingRelay::end).transpose())
                .map_err(CollectError::BackendUnfinished)?;
            let _no_guest_ran_the_calls = (around.map(AroundCalls::end).transpose())
                .map_err(CollectError::AroundCallsUnfinished)?;
            return Ok(CollectOutcome::NotBootedAfterInterrupt {
                dir: Some(dir.0.to_owned()),
            });
        }
        let release = |record: &Record| match &serving {
            Some(ServingRelay::Spawned(backend)) if releases_hello(&plan, record) => {
                backend.release_hello()
            }
            _ => Ok(()),
        };
        let watch = &sockets.paths.qemu_connects;
        let (console, ending) = crate::guest::boot(
            command,
            dir,
            watch,
            started,
            interrupts,
            serving.as_ref().and_then(ServingRelay::spawned_pid),
            release,
        )
        .map_err(CollectError::Boot)?;
        let relay = (serving.map(ServingRelay::finish).transpose())
            .map_err(CollectError::BackendUnfinished)?;
        let vm_actions = (around.map(AroundCalls::finish).transpose())
            .map_err(CollectError::AroundCallsUnfinished)?;
        move_kernel_log(dir)?;
        Collected {
            observation: GuestObservation {
                skipped,
                console,
                ending,
                relay,
                vm_actions,
            },
            executor: setup.executor.clone(),
            host_log: host_log.map(|dir| HostLogSource { dir, since }),
        }
        .write(dir)
        .map_err(CollectError::CollectedUnwritable)?;
        Ok(CollectOutcome::Collected(dir.0.to_owned()))
    }

    fn qemu_command(
        &self,
        qemu: &Path,
        guest: &BootedGuest<'_>,
        dir: RunDir<'_>,
        sockets: &RunSockets,
        serving: Option<&ServingRelay>,
    ) -> Result<Command, CollectError> {
        let ram = Ram {
            mib: self.setup.guest.memory.0,
            shared: serving.is_some(),
        };
        let mut command = Command::new(qemu);
        let _same_command = command
            .args(self.guest_arguments(guest, dir, &sockets.paths.qemu_listens)?)
            .args(ram.arguments());
        if let Some(serving) = serving {
            let device = TransportDevice {
                socket: serving.socket().clone(),
            };
            write_run_file(&dir.transport_config(), device.config_file())?;
            let _same_command = command.arg("-readconfig").arg(dir.transport_config());
        }
        Ok(command)
    }
}

fn move_kernel_log(dir: RunDir<'_>) -> Result<(), CollectError> {
    let in_share = dir.kernel_log_in_share();
    if !in_share.exists() {
        return Ok(());
    }
    fs::rename(&in_share, dir.kernel_log()).map_err(|source| CollectError::KernelLogUnmoved {
        file: in_share,
        source,
    })
}
