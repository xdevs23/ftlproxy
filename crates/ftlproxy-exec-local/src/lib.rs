// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::num::NonZeroU64;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ftlproxy_core::walk::{Completion, VmRef};
use ftlproxy_exec_objects::{Copier, Objects, SessionLog, Table, Vms};
use ftlproxy_executor::{
    CallError, CallOutcome, DisplayFiles, Events, Executor, InProcessExecutor, InProcessSession,
    Session, SessionGroup, errno,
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
use ftlproxy_wire::{
    CharacterMinors, DeviceIdentity, DrmVersion, Errno, Health, PciConfigHeader, SessionFile,
    SessionId, SessionIds,
};
use rustix::fs::{Mode, OFlags};

use character_files::HostFile;
pub use character_files::{CharacterFiles, GroupFiles};
pub use exports::Exports;
use fences::Fences;
use in_process::BoundMemory;
pub use node::WakeSignal;
use node::{RenderNode, plain};
pub use open_error::LocalOpenError;
pub use timelines::Timelines;
use watches::Watches;

mod call;
mod character;
mod character_files;
mod exports;
mod fences;
mod file_mapping;
mod file_readiness;
mod in_process;
mod node;
mod open_error;
mod timelines;
mod usage;
mod watches;

use call::{CallInput, execute_deferred, execute_sync};
use character::CharacterFile;

pub struct Local<V> {
    render: Arc<Path>,
    wake: WakeSignal,
    vendor: V,
    driver: Arc<[u8]>,
    sessions: SessionIds,
    exports: Arc<Exports>,
    timelines: Arc<Timelines>,
    character_files: Arc<CharacterFiles>,
    gpu: Option<u32>,
    log: Option<Arc<Log>>,
}

impl<V: HostVendorDriver> Local<V> {
    /// # Errors
    ///
    /// Fails with [`LocalOpenError`] when the node cannot be opened, fails `DRM_IOCTL_VERSION`,
    /// `pick` gives no vendor for its driver, or the driver does not tell the id of its GPU.
    pub fn open(
        render: PathBuf,
        wake: WakeSignal,
        log: Option<Arc<Log>>,
        pick: impl FnOnce(&[u8]) -> Option<V>,
    ) -> Result<Local<V>, LocalOpenError> {
        let fd = open_node(&render).map_err(LocalOpenError::NodeUnopened)?;
        let version = (drm_version(fd.as_fd()))
            .map_err(|errno| LocalOpenError::VersionUnread(ftlproxy_executor::io_error(errno)))?;
        let vendor = pick_vendor(&version.name, pick).map_err(LocalOpenError::DriverUnserved)?;
        vendor
            .check_release()
            .map_err(|unknown| LocalOpenError::DriverRejected(Box::new(unknown)))?;
        let render: Arc<Path> = Arc::from(render);
        let driver: Arc<[u8]> = Arc::from(version.name);
        let node = RenderNode::new(fd, wake, vendor, render.clone(), driver.clone())
            .map_err(LocalOpenError::GpuUnread)?;
        let gpu = (vendor.gpu(&node))
            .map_err(|errno| LocalOpenError::GpuUnread(ftlproxy_executor::io_error(errno)))?;
        Ok(Local {
            render,
            wake,
            vendor,
            driver,
            sessions: SessionIds::default(),
            exports: Arc::default(),
            timelines: Arc::default(),
            character_files: Arc::default(),
            gpu,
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

    fn session(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<LocalSession<V>, Errno> {
        let vendor = self.vendor.on(file).ok_or(Errno::ENODEV)?;
        let node = self.node_file(file)?;
        let id = self.sessions.next().ok_or(Errno::ENOMEM)?;
        let log = self.log.clone();
        LocalSession::new(
            id,
            vendor,
            node,
            events,
            log,
            page_size(),
            SessionTables {
                exports: self.exports.clone(),
                timelines: self.timelines.clone(),
                character_files: self.character_files.of_group(group),
                gpu: self.gpu,
            },
        )
    }

    fn node_file(&self, file: SessionFile) -> Result<NodeFile, Errno> {
        match file {
            SessionFile::Render => {
                let node = self.node().map_err(|error| errno(&error))?;
                Ok(NodeFile {
                    file: node.file().clone(),
                    node: Arc::new(node),
                })
            }
            SessionFile::Character(index) => {
                let path = (self.vendor.character_file(index, &self.render))
                    .map_err(|unknown| unknown.errno())?;
                let node = CharacterFile::open(&path, self.wake).map_err(|error| errno(&error))?;
                Ok(NodeFile {
                    file: node.file().clone(),
                    node: Arc::new(node),
                })
            }
        }
    }

    fn read_identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        let (fd, drm) = self.reopen().map_err(|error| errno(&error))?;
        let mut pci_config = PciConfigHeader([0; _]);
        (sysfs(&fd).and_then(|device| File::open(device.join("config"))))
            .and_then(|mut config| config.read_exact(&mut pci_config.0))
            .map_err(|error| errno(&error))?;
        Ok(DeviceIdentity {
            pci_config,
            drm,
            character_minors: CharacterMinors::from_minors(self.character_minors()?),
        })
    }

    /// The minor of the host file of each character device of the vendor, at its index.
    fn character_minors(&self) -> Result<Vec<u32>, Errno> {
        (self.vendor.character_indices())
            .map(|index| {
                let path = (self.vendor.character_file(index, &self.render))
                    .map_err(|unknown| unknown.errno())?;
                let device = fs::metadata(path).map_err(|error| errno(&error))?.rdev();
                Ok(rustix::fs::minor(device))
            })
            .collect()
    }
}

impl<V: HostVendorDriver> Executor for Local<V> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        self.read_identity()
    }

    fn open(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        Ok(Box::new(self.session(group, events, file)?))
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
    fn open_in_process(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.session(group, events, file)?))
    }
}

/// The host file of a session: the node that runs its ioctls, and the file of the node whose use of
/// the engines the session reports when it ends.
pub struct NodeFile {
    pub node: Arc<dyn Node>,
    pub file: Arc<File>,
}

/// The shared executor tables handed to each [`LocalSession`].
#[derive(Clone, Default)]
pub struct SessionTables {
    pub exports: Arc<Exports>,
    pub timelines: Arc<Timelines>,
    pub character_files: GroupFiles,
    /// The id by which the driver names the GPU of the device, for a driver whose calls name a GPU.
    pub gpu: Option<u32>,
}

pub struct LocalSession<V: HostVendorDriver> {
    id: SessionId,
    vendor: V,
    watches: Watches<V>,
    state: SessionState,
    file: HostFile,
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

struct SessionState {
    node: Arc<dyn Node>,
    events: Events,
    banned: BannedQueues,
    objects: Objects,
    vms: Vms,
    queues: Table<Queue>,
    fences: Fences,
    memory: BoundMemory,
    lost: Arc<AtomicBool>,
    page: NonZeroU64,
    character_files: GroupFiles,
    gpu: Option<u32>,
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
        tables: &SessionTables,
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
                tables.timelines.clone(),
                banned.clone(),
                queue_banned,
                lost.clone(),
            ),
            events,
            banned,
            objects: Objects::new(copier),
            memory: BoundMemory::new(vendor, node.clone()),
            node,
            vms: Vms::new(file_vm),
            queues: Table::default(),
            lost,
            page,
            character_files: tables.character_files.clone(),
            gpu: tables.gpu,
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
        vm.session_vm().and_then(|vm| self.vms.completion(vm))
    }

    fn default_bind_queue(&mut self, vm: SessionVm) -> Result<QueueId, Errno> {
        let queues = &mut self.queues;
        self.vms.default_bind_queue(vm, |completion| {
            let queue = Queue {
                handle: None,
                vm,
                completion,
            };
            Ok(QueueId(queues.insert(queue)?))
        })
    }

    fn close_vm(&mut self, id: VmId) -> Result<(), Errno> {
        let vm = SessionVm::Created(id);
        let bind_queue = self.vms.bind_queue(vm);
        self.vms.remove(id)?;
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
        let completion = self.vms.completion(vm).ok_or(Errno::EIO)?;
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
    /// # Errors
    ///
    /// Fails with `EEXIST` for a session on a character device whose id the group of the session
    /// lists already.
    pub fn new(
        id: SessionId,
        vendor: V,
        NodeFile { node, file }: NodeFile,
        events: Events,
        log: Option<Arc<Log>>,
        page: NonZeroU64,
        tables: SessionTables,
    ) -> Result<LocalSession<V>, Errno> {
        let copier_log = (log.clone()).map(|log| SessionLog { log, session: id });
        let banned = BannedQueues::default();
        let file = match vendor.file() {
            SessionFile::Render => HostFile::Render(file),
            SessionFile::Character(_) => {
                HostFile::Character(tables.character_files.list(id, file)?)
            }
        };
        Ok(LocalSession {
            id,
            vendor,
            watches: Watches::new(vendor, node.clone(), events.clone(), banned.clone()),
            state: SessionState::new(vendor, node, events, banned, copier_log, page, &tables),
            file,
            exports: tables.exports,
            timelines: tables.timelines,
            log,
        })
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

    fn call_deferred_bounded(
        &mut self,
        nr: u32,
        args: &[u8],
        segments: &[u8],
        max_return_segments: u32,
    ) -> Result<CallOutcome, CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        let call = CallInput {
            nr,
            args,
            segments,
            max_return_segments,
        };
        let outcome = execute_deferred(&self.vendor, call, &mut self.state).map_err(Into::into);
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
                counters: usage::engine_counters(self.file.file(), |name| {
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
            SessionRequest::Call {
                nr,
                args,
                segments,
                max_return_segments,
            } => {
                let call = CallInput {
                    nr,
                    args,
                    segments,
                    max_return_segments,
                };
                SessionReply::Executed(execute_sync(&self.vendor, call, state)?)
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
            SessionRequest::WatchFile(watch) => {
                if self.vendor.file() == SessionFile::Render {
                    return Err(Errno::ENODEV.into());
                }
                self.watches.start_file(watch, self.file.file().clone())?;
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
            SessionRequest::DefaultBindQueue(vm) => {
                SessionReply::DefaultBindQueue(state.default_bind_queue(vm)?)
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
