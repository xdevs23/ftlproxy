// SPDX-License-Identifier: GPL-3.0-only

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use clap::ValueEnum;
use ftlproxy_core::EngineClass;
use ftlproxy_exec::open_policed_local;
use ftlproxy_exec_local::WakeSignal;
use ftlproxy_exec_wrappers::Logged;
use ftlproxy_executor::{
    Events, Executor, InProcessExecutor, InProcessSession, SessionGroup, io_error,
};
use ftlproxy_log::LogFile;
use ftlproxy_uapi::narrow_usize;
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::SessionFile;
use ftlproxy_wire::session::{SessionEvent, WatchId};

pub(crate) use failure::SelfTestFailed;
use failure::StepFailure;
use found::Found;
pub(crate) use region::Region;
use setup::Bind;

mod batch;
mod failure;
mod found;
mod in_process;
mod ioctl;
mod region;
mod setup;
mod speed;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(crate) enum Engine {
    /// The render engine.
    Render,
    /// A compute engine.
    Compute,
}

impl Engine {
    fn class(self) -> EngineClass {
        match self {
            Engine::Render => EngineClass::Render,
            Engine::Compute => EngineClass::Compute,
        }
    }
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Engine::Render => "render",
            Engine::Compute => "compute",
        })
    }
}

const SIZE: u64 = 64 * 1024;
const ADDRESS: u64 = 0x10_0000;
const STORED: u64 = 256;
const STORED_AT: usize = const { narrow_usize(STORED) };
const FENCE: u64 = 512;
const FENCE_AT: usize = const { narrow_usize(FENCE) };
const VALUE: u32 = 0x5e1f_7e57;
const DONE: u64 = 0x0d0e_0000_0000_0001;
const WATCH: WatchId = WatchId(1);

#[derive(Clone, Copy, Debug)]
pub(crate) enum Step {
    Open,
    Engine,
    Memory,
    Vm,
    BindQueue,
    Object,
    Batch,
    Bind,
    Queue,
    Watch,
    Exec,
    Completion,
    Ban,
    Stored,
    Changes,
    InProcess(in_process::Step),
    Unbind,
    Teardown,
    Speed(Region),
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Step::Open => "open",
            Step::Engine => "engine",
            Step::Memory => "memory",
            Step::Vm => "vm",
            Step::BindQueue => "default bind queue",
            Step::Object => "object",
            Step::Batch => "batch",
            Step::Bind => "bind",
            Step::Queue => "queue",
            Step::Watch => "watch",
            Step::Exec => "exec",
            Step::Completion => "completion",
            Step::Ban => "ban",
            Step::Stored => "stored",
            Step::Changes => "changes",
            Step::InProcess(step) => step.name(),
            Step::Unbind => "unbind",
            Step::Teardown => "teardown",
            Step::Speed(Region::System) => "system speed",
            Step::Speed(Region::Vram) => "vram speed",
        };
        f.write_str(name)
    }
}

fn step<T>(
    step: Step,
    run: impl FnOnce() -> Result<(T, Found), StepFailure>,
) -> Result<T, SelfTestFailed> {
    match run() {
        Ok((value, found)) => {
            println!("{step}: ok: {found}");
            Ok(value)
        }
        Err(source) => Err(SelfTestFailed::StepFailed { step, source }),
    }
}

pub(crate) fn run(
    render: &Path,
    wake: WakeSignal,
    log_dir: &Path,
    engine: Engine,
    pat_override: Option<u16>,
) -> Result<(), SelfTestFailed> {
    let file = LogFile::create(log_dir, "ftlproxy-xe-self-test").map_err(|source| {
        SelfTestFailed::LogUncreated {
            dir: log_dir.to_owned(),
            source,
        }
    })?;
    let log = file.log();
    let (sender, events) = mpsc::channel();
    let sink: Events = Arc::new(move |event| {
        let _unread = sender.send(event);
    });
    let mut session = step(Step::Open, || {
        let policed = open_policed_local(render.to_path_buf(), wake, Some(log.clone()), pick_xe)
            .map_err(|source| StepFailure::ExecutorUnopened {
                render: render.to_owned(),
                source,
            })?;
        let vendor = policed.vendor();
        let executor = Logged::new(policed, log.clone(), vendor);
        let identity = executor
            .identity()
            .map_err(|errno| StepFailure::IdentityUnread(io_error(errno)))?;
        let name = String::from_utf8_lossy(&identity.drm.name).into_owned();
        let session =
            (executor.open_in_process(SessionGroup::distinct(), sink, SessionFile::Render))
                .map_err(|errno| StepFailure::SessionUnopened(io_error(errno)))?;
        let found = setup::Found::Opened {
            render: render.display().to_string(),
            driver: name,
            session: session.id().0,
        };
        Ok((session, found.into()))
    })?;
    let mut test = SelfTest {
        session: &mut *session,
        events,
        log: &file,
    };
    let tested = test.run(engine, pat_override);
    drop(session);
    if let Some(incomplete) = log.write_failure() {
        return tested.and(Err(SelfTestFailed::LogIncomplete(incomplete)));
    }
    println!("log: {log}");
    tested
}

fn pick_xe(name: &[u8]) -> Option<Vendor> {
    Vendor::from_drm_name(name).filter(|vendor| vendor.drm_name() == ftlproxy_xe::DRIVER_NAME)
}

struct SelfTest<'a> {
    session: &'a mut dyn InProcessSession,
    events: Receiver<SessionEvent>,
    log: &'a LogFile,
}

impl SelfTest<'_> {
    fn run(&mut self, engine: Engine, pat_override: Option<u16>) -> Result<(), SelfTestFailed> {
        let instance = step(Step::Engine, || self.engine(engine))?;
        let placement = step(Step::Memory, || self.system_memory())?;
        let vm = step(Step::Vm, || self.vm())?;
        step(Step::BindQueue, || self.bind_queue(vm))?;
        let object = step(Step::Object, || self.object(placement))?;
        step(Step::Batch, || self.batch(object, 0, &[ADDRESS + STORED]))?;
        let pat_index = step(Step::Bind, || self.bind_object(vm, object, pat_override))?;
        let queue = step(Step::Queue, || self.queue(vm, instance))?;
        step(Step::Watch, || self.watch(object, queue))?;
        let fence = step(Step::Exec, || {
            self.exec(queue, ADDRESS, Some(ADDRESS + FENCE))
        })?;
        step(Step::Completion, || self.completion(fence))?;
        step(Step::Ban, || self.ban(queue))?;
        step(Step::Stored, || self.stored(object))?;
        step(Step::Changes, || self.changes(object))?;
        self.run_in_process(vm, queue, object, pat_index)?;
        step(Step::Unbind, || {
            self.bind(vm, Bind::Unmap { addr: ADDRESS })
        })?;
        step(Step::Teardown, || self.teardown(vm, object, queue))?;
        step(Step::Speed(Region::System), || self.speed(Region::System))?;
        step(Step::Speed(Region::Vram), || self.speed(Region::Vram))
    }
}
