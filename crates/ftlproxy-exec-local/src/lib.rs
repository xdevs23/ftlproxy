// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::num::NonZeroU64;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ftlproxy_core::walk::{Completion, VmRef};
use ftlproxy_exec_objects::{Copier, Objects, SessionLog, Table};
use ftlproxy_executor::{
    CallError, CallOutcome, DisplayFiles, Events, Executor, InProcessExecutor, InProcessSession,
    Session, errno,
};
use ftlproxy_host_driver::device_file::drm_version;
use ftlproxy_host_driver::{HostVendorDriver, Node, page_size, pick_vendor, syncobj};
use ftlproxy_log::{Event, Log};
use ftlproxy_mutex_lock::lock;
use ftlproxy_uapi::drm::DrmGemClose;
use ftlproxy_wire::session::{
    ExportId, Fence, ObjectId, QueueId, SessionEvent, SessionReply, SessionRequest, SessionVm,
    TimelineId, VmId,
};
use ftlproxy_wire::{DeviceIdentity, DrmVersion, Errno, Health, PciConfigHeader, SessionId};
use rustix::fs::{Mode, OFlags};

pub use exports::Exports;
use fences::Fences;
use in_process::BoundMemory;
pub use node::WakeSignal;
use node::{RenderNode, plain};
pub use open_error::LocalOpenError;
pub use timelines::Timelines;
use watches::Watches;

mod call;
mod exports;
mod fences;
mod in_process;
mod node;
mod open_error;
mod timelines;
mod usage;
mod watches;

use call::{execute_deferred, execute_sync};

pub struct Local<V> {
    render: Arc<Path>,
    wake: WakeSignal,
    vendor: V,
    driver: Arc<[u8]>,
    sessions: AtomicU32,
    exports: Arc<Exports>,
    timelines: Arc<Timelines>,
    log: Option<Arc<Log>>,
}

impl<V: HostVendorDriver> Local<V> {
    /// # Errors
    ///
    /// Fails with [`LocalOpenError`] when the node cannot be opened, fails `DRM_IOCTL_VERSION`, or
    /// `pick` gives no vendor for its driver.
    pub fn open(
        render: PathBuf,
        wake: WakeSignal,
        log: Option<Arc<Log>>,
        pick: impl FnOnce(&[u8]) -> Option<V>,
    ) -> Result<Local<V>, LocalOpenError> {
        let node = open_node(&render).map_err(LocalOpenError::NodeUnopened)?;
        let version = (drm_version(node.as_fd()))
            .map_err(|errno| LocalOpenError::VersionUnread(ftlproxy_executor::io_error(errno)))?;
        let vendor = pick_vendor(&version.name, pick).map_err(LocalOpenError::DriverUnserved)?;
        Ok(Local {
            render: Arc::from(render),
            wake,
            vendor,
            driver: Arc::from(version.name),
            sessions: AtomicU32::new(0),
            exports: Arc::default(),
            timelines: Arc::default(),
            log,
        })
    }

    #[must_use]
    pub fn vendor(&self) -> V {
        self.vendor
    }

    /// # Errors
    ///
    /// Fails when the render node cannot be opened, or its device in sysfs cannot be resolved.
    pub fn device(&self) -> io::Result<String> {
        let device = fs::canonicalize(sysfs(&self.reopen()?.0)?)?;
        let name = device
            .file_name()
            .ok_or_else(|| io::Error::other(format!("{} has no file name", device.display())))?;
        Ok(name.to_string_lossy().into_owned())
    }

    fn reopen(&self) -> io::Result<(OwnedFd, DrmVersion<Vec<u8>>)> {
        reopen_render(&self.render, &self.driver)
    }

    fn node(&self) -> io::Result<RenderNode<V>> {
        RenderNode::new(
            self.reopen()?.0,
            self.wake,
            self.vendor,
            self.render.clone(),
            self.driver.clone(),
        )
    }

    fn session(&self, events: Events) -> Result<LocalSession<V>, Errno> {
        let node = self.node().map_err(|error| errno(&error))?;
        let id = SessionId(self.sessions.fetch_add(1, Ordering::Relaxed) + 1);
        let file = node.file().clone();
        let log = self.log.clone();
        let node = NodeFile {
            node: Arc::new(node),
            file,
        };
        Ok(LocalSession::new(
            id,
            self.vendor,
            node,
            events,
            log,
            page_size(),
            SessionTables {
                exports: self.exports.clone(),
                timelines: self.timelines.clone(),
            },
        ))
    }

    fn read_identity(&self) -> io::Result<DeviceIdentity<Vec<u8>>> {
        let (fd, drm) = self.reopen()?;
        let mut pci_config = PciConfigHeader([0; _]);
        File::open(sysfs(&fd)?.join("config"))?.read_exact(&mut pci_config.0)?;
        Ok(DeviceIdentity { pci_config, drm })
    }
}

impl<V: HostVendorDriver> Executor for Local<V> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        self.read_identity().map_err(|error| errno(&error))
    }

    fn open(&self, events: Events) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(self.session(events)?))
    }

    fn health(&self) -> Health {
        match self.reopen() {
            Ok(_) => Health::Ok,
            Err(_) => Health::Lost,
        }
    }

    fn replies(&self) -> bool {
        true
    }

    fn runs_work(&self) -> bool {
        true
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        self.exports.release(export)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        Some(self)
    }
}

impl<V: HostVendorDriver> DisplayFiles for Local<V> {
    fn redeem_buffer(&self, export: ExportId) -> Result<OwnedFd, Errno> {
        self.exports.clone_fd(export)
    }

    fn redeem_timeline(&self, timeline: TimelineId) -> Result<OwnedFd, Errno> {
        self.timelines.clone_fd(timeline)
    }

    fn release_timeline(&self, timeline: TimelineId) {
        self.timelines.release(timeline);
    }
}

impl<V: HostVendorDriver> InProcessExecutor for Local<V> {
    fn open_in_process(&self, events: Events) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.session(events)?))
    }
}

/// The render node of a session: the node that runs its ioctls, and the file of the node whose use
/// of the engines the session reports when it ends.
pub struct NodeFile {
    pub node: Arc<dyn Node>,
    pub file: Arc<File>,
}

/// The shared executor tables handed to each [`LocalSession`].
#[derive(Clone, Default)]
pub struct SessionTables {
    pub exports: Arc<Exports>,
    pub timelines: Arc<Timelines>,
}

pub struct LocalSession<V: HostVendorDriver> {
    id: SessionId,
    vendor: V,
    watches: Watches<V>,
    state: SessionState,
    file: Arc<File>,
    exports: Arc<Exports>,
    timelines: Arc<Timelines>,
    log: Option<Arc<Log>>,
}

#[derive(Clone, Default)]
pub(crate) struct BannedQueues(Arc<Mutex<HashMap<QueueId, bool>>>);

impl BannedQueues {
    pub(crate) fn register(&self, queue: QueueId) {
        let _fresh_queue = lock(&self.0).insert(queue, false);
    }

    pub(crate) fn remove(&self, queue: QueueId) {
        let _removed_ban = lock(&self.0).remove(&queue);
    }

    pub(crate) fn is_banned(&self, queue: QueueId) -> bool {
        lock(&self.0).get(&queue).copied().unwrap_or(false)
    }

    pub(crate) fn emit_if_open(&self, queue: QueueId, events: &Events) {
        let mut queues = lock(&self.0);
        if let Some(banned) = queues.get_mut(&queue)
            && !*banned
        {
            *banned = true;
            events(SessionEvent::QueueBanned(queue));
        }
    }
}

pub(crate) fn query_queue_banned(
    check: impl FnOnce(&dyn Node, u32) -> Result<bool, Errno>,
    node: &dyn Node,
    handle: u32,
) -> Result<bool, Errno> {
    match check(node, handle) {
        Ok(banned) => Ok(banned),
        Err(Errno::EOPNOTSUPP | Errno::ENOENT) => Ok(false),
        Err(errno) => Err(errno),
    }
}

struct VmEntry {
    completion: Completion,
    bind_queue: Option<QueueId>,
}

struct SessionState {
    node: Arc<dyn Node>,
    events: Events,
    banned: BannedQueues,
    objects: Objects,
    vms: HashMap<SessionVm, VmEntry>,
    queues: Table<Queue>,
    fences: Fences,
    memory: BoundMemory,
    lost: Arc<AtomicBool>,
    page: NonZeroU64,
}

struct Queue {
    handle: Option<u32>,
    vm: SessionVm,
    completion: Completion,
}

impl SessionState {
    fn new<V: HostVendorDriver>(
        vendor: V,
        node: Arc<dyn Node>,
        events: Events,
        banned: BannedQueues,
        log: Option<SessionLog>,
        page: NonZeroU64,
        timelines: Arc<Timelines>,
    ) -> SessionState {
        let engine_node = node.clone();
        let copier = Copier::new(move || vendor.copy_engine(&engine_node), log);
        let file_vm = vendor.file_vm();
        let queue_banned =
            Arc::new(move |node: &dyn Node, handle: u32| vendor.queue_banned(node, handle));
        let lost = Arc::new(AtomicBool::new(false));
        SessionState {
            fences: Fences::new(
                node.clone(),
                events.clone(),
                timelines,
                banned.clone(),
                queue_banned,
                lost.clone(),
            ),
            events,
            banned,
            objects: Objects::new(copier),
            memory: BoundMemory::new(vendor, node.clone()),
            node,
            vms: file_vm
                .map(|completion| {
                    (
                        SessionVm::OfFile,
                        VmEntry {
                            completion,
                            bind_queue: None,
                        },
                    )
                })
                .into_iter()
                .collect(),
            queues: Table::default(),
            lost,
            page,
        }
    }

    fn mark_lost(&self) {
        self.lost.store(true, Ordering::Release);
    }

    fn queue_handle(&self, queue: QueueId) -> Result<u32, Errno> {
        self.queues.get(queue.get())?.handle.ok_or(Errno::ENOENT)
    }

    fn signals_timeline(&self, queue: QueueId) -> Result<bool, Errno> {
        Ok(self.queues.get(queue.get())?.completion == Completion::Syncobj)
    }

    fn vm_completion(&self, vm: VmRef) -> Option<Completion> {
        vm.session_vm()
            .and_then(|vm| self.vms.get(&vm))
            .map(|entry| entry.completion)
    }

    fn vm_bind_queue(&self, vm: SessionVm) -> Result<QueueId, Errno> {
        self.vms
            .get(&vm)
            .and_then(|entry| entry.bind_queue)
            .ok_or(Errno::EINVAL)
    }

    fn add_vm(&mut self, vm: VmId, completion: Completion) -> Result<Option<QueueId>, Errno> {
        let session_vm = SessionVm::Created(vm);
        let bind_queue = match completion {
            Completion::Syncobj => Some(QueueId(self.queues.insert(Queue {
                handle: None,
                vm: session_vm,
                completion,
            })?)),
            Completion::UserFence => None,
        };
        let replaced = self.vms.insert(
            session_vm,
            VmEntry {
                completion,
                bind_queue,
            },
        );
        debug_assert!(replaced.is_none());
        Ok(bind_queue)
    }

    fn close_vm(&mut self, vm: VmId) -> Result<(), Errno> {
        let vm = SessionVm::Created(vm);
        let entry = self.vms.remove(&vm);
        let bind_queue = entry.and_then(|entry| entry.bind_queue);
        let vm_queues: Vec<QueueId> = self
            .queues
            .iter()
            .filter_map(|(id, queue)| (queue.vm == vm).then(|| QueueId::new(id)).flatten())
            .collect();
        for queue in vm_queues {
            let drained = if Some(queue) == bind_queue {
                let removed = self.queues.remove(queue.get());
                debug_assert!(removed.is_some());
                self.fences.remove(queue)
            } else {
                self.fences.drain(queue)
            };
            if let Err(errno) = drained {
                self.mark_lost();
                return Err(errno);
            }
        }
        self.memory.release_vm(vm);
        Ok(())
    }

    fn add_queue(&mut self, handle: u32, vm: VmRef) -> Result<QueueId, Errno> {
        let vm = vm.session_vm().ok_or(Errno::EIO)?;
        let completion = self.vms.get(&vm).ok_or(Errno::EIO)?.completion;
        let id = QueueId(self.queues.insert(Queue {
            handle: Some(handle),
            vm,
            completion,
        })?);
        self.banned.register(id);
        Ok(id)
    }

    fn close_queue(&mut self, queue: QueueId) -> Result<(), Errno> {
        let removed = self.queues.remove(queue.get());
        debug_assert!(removed.is_some());
        if let Err(errno) = self.fences.remove(queue) {
            self.mark_lost();
            return Err(errno);
        }
        self.banned.remove(queue);
        Ok(())
    }

    fn export(&self, object: ObjectId, exports: &Exports) -> Result<ExportId, Errno> {
        let handle = self.objects.exportable_handle(object)?;
        let size = self.objects.size(object)?;
        let buffer = self.node.handle_to_fd(handle)?;
        exports.insert(buffer, size)
    }

    fn import(&mut self, export: ExportId, exports: &Exports) -> Result<ObjectId, Errno> {
        let export = exports.get(export)?;
        let handle = self.node.fd_to_handle(export.buffer.as_fd())?;
        if self.objects.has_handle(handle) {
            return Err(Errno::EEXIST);
        }
        let imported = self.objects.insert_imported(handle, export.size, None);
        if imported.is_err() {
            let mut close = DrmGemClose { handle, pad: 0 };
            let _closed_with_the_session_if_not_now = plain(&*self.node, &mut close);
        }
        imported
    }

    fn export_timeline(&mut self, timelines: &Timelines) -> Result<TimelineId, Errno> {
        let handle = syncobj::create(&*self.node, false)?;
        let exported = syncobj::handle_to_fd(&*self.node, handle);
        if syncobj::destroy(&*self.node, handle).is_err() {
            self.mark_lost();
        }
        timelines.insert(exported?)
    }

    fn signal_timeline(
        &mut self,
        timeline: TimelineId,
        point: u64,
        after: Option<Fence>,
        timelines: &Timelines,
    ) -> Result<(), Errno> {
        let fd = timelines.get(timeline)?;
        let dst_handle = syncobj::fd_to_handle(&*self.node, fd.as_fd())?;
        let outcome = match after {
            Some(fence) => match self.fences.syncobj(fence.queue) {
                Some(src_handle) => syncobj::transfer_point(
                    &*self.node,
                    src_handle,
                    fence.point.get(),
                    dst_handle,
                    point,
                ),
                None => Err(Errno::ENOENT),
            },
            None if point == 0 => syncobj::signal_binary(&*self.node, dst_handle),
            None => syncobj::signal_timeline(&*self.node, dst_handle, point),
        };
        if syncobj::destroy(&*self.node, dst_handle).is_err() {
            self.mark_lost();
        }
        outcome
    }

    fn watch_timeline(
        &mut self,
        timeline: TimelineId,
        point: u64,
        timelines: &Timelines,
    ) -> Result<(), Errno> {
        let fd = timelines.get(timeline)?;
        if self.fences.is_watching_timeline(timeline, point) {
            return Ok(());
        }
        let handle = syncobj::fd_to_handle(&*self.node, fd.as_fd())?;
        let outcome = self.fences.watch_timeline(timeline, handle, point);
        if syncobj::destroy(&*self.node, handle).is_err() {
            self.mark_lost();
        }
        outcome
    }
}

impl<V: HostVendorDriver> LocalSession<V> {
    #[must_use]
    pub fn new(
        id: SessionId,
        vendor: V,
        NodeFile { node, file }: NodeFile,
        events: Events,
        log: Option<Arc<Log>>,
        page: NonZeroU64,
        SessionTables { exports, timelines }: SessionTables,
    ) -> LocalSession<V> {
        let copier_log = (log.clone()).map(|log| SessionLog { log, session: id });
        let banned = BannedQueues::default();
        LocalSession {
            id,
            vendor,
            watches: Watches::new(vendor, node.clone(), events.clone(), banned.clone()),
            state: SessionState::new(
                vendor,
                node,
                events,
                banned,
                copier_log,
                page,
                timelines.clone(),
            ),
            file,
            exports,
            timelines,
            log,
        }
    }

    fn lost(&self) -> bool {
        if self.state.lost.load(Ordering::Acquire) {
            return true;
        }
        if self.state.fences.failed() {
            self.state.mark_lost();
            return true;
        }
        false
    }
}

impl<V: HostVendorDriver> Session for LocalSession<V> {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        let reply = self.serve(request);
        if matches!(reply, Err(CallError::Lost)) {
            self.state.mark_lost();
        }
        reply
    }

    fn call_deferred(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
    ) -> Result<CallOutcome, CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        let outcome =
            execute_deferred(&self.vendor, nr, args, segments, &mut self.state).map_err(Into::into);
        if matches!(outcome, Err(CallError::Lost)) {
            self.state.mark_lost();
        }
        outcome
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        if self.state.fences.wait_retained(None).is_err() {
            self.state.mark_lost();
            return Err(CallError::Lost);
        }
        Ok(())
    }
}

impl<V: HostVendorDriver> Drop for LocalSession<V> {
    fn drop(&mut self) {
        if let Some(log) = &self.log {
            log.write(Event::EngineBusy {
                session: self.id.0,
                counters: usage::engine_counters(&self.file, |name| {
                    self.vendor.counted_engine(name)
                }),
            });
        }
    }
}

impl<V: HostVendorDriver> LocalSession<V> {
    fn serve(
        &mut self,
        request: SessionRequest<&[u8]>,
    ) -> Result<SessionReply<Vec<u8>>, CallError> {
        let state = &mut self.state;
        let node = &*state.node;
        Ok(match request {
            SessionRequest::Call { nr, args, segments } => {
                SessionReply::Executed(execute_sync(&self.vendor, nr, args, segments, state)?)
            }
            SessionRequest::Read(range) => SessionReply::Bytes(state.objects.read(node, range)?),
            SessionRequest::Write(changes) => {
                state.objects.write(node, changes)?;
                SessionReply::Done
            }
            SessionRequest::ReadChanged(ranges) => {
                SessionReply::Changes(state.objects.read_changed(node, ranges)?)
            }
            SessionRequest::Watch(watch) => {
                let queue = watch
                    .queue
                    .map(|id| state.queue_handle(id).map(|handle| (id, handle)))
                    .transpose()?;
                let (mapping, size) = state.objects.mapping(node, watch.object)?;
                self.watches.start(watch, queue, mapping, size)?;
                SessionReply::Done
            }
            SessionRequest::WatchQueue(watch) => {
                let host_handle = state.queue_handle(watch.queue)?;
                self.watches
                    .start_queue(watch.watch, watch.queue, host_handle)?;
                SessionReply::Done
            }
            SessionRequest::CancelWatch { watch } => {
                self.watches.cancel(watch)?;
                SessionReply::Done
            }
            SessionRequest::Export(object) => {
                SessionReply::Exported(state.export(object, &self.exports)?)
            }
            SessionRequest::Import(export) => {
                SessionReply::Imported(state.import(export, &self.exports)?)
            }
            SessionRequest::ExportTimeline => {
                SessionReply::TimelineExported(state.export_timeline(&self.timelines)?)
            }
            SessionRequest::SignalTimeline {
                timeline,
                point,
                after,
            } => {
                state.signal_timeline(timeline, point, after, &self.timelines)?;
                SessionReply::Done
            }
            SessionRequest::WatchTimeline { timeline, point } => {
                state.watch_timeline(timeline, point, &self.timelines)?;
                SessionReply::Done
            }
        })
    }
}

pub(crate) fn reopen_render(
    render: &Path,
    driver: &[u8],
) -> io::Result<(OwnedFd, DrmVersion<Vec<u8>>)> {
    let fd = open_node(render)?;
    let version = drm_version(fd.as_fd()).map_err(ftlproxy_executor::io_error)?;
    if version.name != driver {
        return Err(ftlproxy_executor::io_error(Errno::ENODEV));
    }
    Ok((fd, version))
}

fn open_node(render: &Path) -> io::Result<OwnedFd> {
    let flags = OFlags::RDWR | OFlags::CLOEXEC;
    Ok(rustix::fs::open(render, flags, Mode::empty())?)
}

fn sysfs(node: &OwnedFd) -> io::Result<PathBuf> {
    let rdev = rustix::fs::fstat(node)?.st_rdev;
    let (major, minor) = (rustix::fs::major(rdev), rustix::fs::minor(rdev));
    Ok(PathBuf::from(format!(
        "/sys/dev/char/{major}:{minor}/device"
    )))
}

fn queue_id(raw: u32) -> Result<QueueId, Errno> {
    QueueId::new(raw).ok_or(Errno::ENOENT)
}

fn host_buffer(len: usize, sent: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
    buffer.extend_from_slice(sent);
    buffer.resize(len, 0);
    Ok(buffer)
}
