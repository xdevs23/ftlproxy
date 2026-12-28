// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::ffi::c_void;
use std::fs::File;
use std::num::NonZeroU64;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::thread::RawPthread;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ftlproxy_core::character::FileRegistry;
use ftlproxy_core::walk::{
    BindQueue, Binding, BoundObject, Completion, Dir, Field, Link, Name, RecordList, Registry,
    Report, Rule, SignalSyncs, SubmittedWork, SyncArray, Visitor, VmRef, WaitSyncs, Walk,
};
use ftlproxy_exec_objects::{Objects, Vms};
use ftlproxy_exec_snapshot::{Replay, Snapshot};
use ftlproxy_executor::{
    BindCall, CallError, DisplayFiles, Events, Executor, InProcess, InProcessExecutor,
    InProcessSession, MemoryBind, MemoryChange, MemoryError, MemoryWatch, ObjectFile,
    ObjectFileError, Session, SessionGroup, errno,
};
use ftlproxy_host_driver::{DeviceFile, Mapped, Node, wire_errno};
use ftlproxy_mutex_lock::lock;
use ftlproxy_walk::{walk_each, walk_each_record};
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{
    Executed, ExportId, ObjectId, QueueId, SessionReply, SessionRequest, SessionVm, VmId, Watch,
};
use ftlproxy_wire::{Called, DeviceIdentity, Errno, Health, SessionFile, SessionId, SessionIds};
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};

use exports::{Export, Exports};

mod exports;

pub struct Emulated<R> {
    registry: R,
    replay: Replay,
    sessions: SessionIds,
    buffers: Arc<Buffers>,
    exports: Arc<Exports>,
    page: NonZeroU64,
}

/// The buffers of the emulated device, by the number that each object of a session has as its
/// handle: the objects of two sessions have the same handle when they share their bytes.
#[derive(Default)]
struct Buffers(AtomicU32);

impl Buffers {
    fn next(&self) -> Result<u32, Errno> {
        let given = |last: u32| last.checked_add(1);
        let last = self
            .0
            .try_update(Ordering::Relaxed, Ordering::Relaxed, given);
        last.ok().and_then(given).ok_or(Errno::ENOMEM)
    }
}

impl<R> Emulated<R> {
    pub fn new(registry: R, snapshot: Snapshot, page: NonZeroU64) -> Emulated<R> {
        Emulated {
            registry,
            replay: Replay::new(snapshot),
            sessions: SessionIds::default(),
            buffers: Arc::default(),
            exports: Arc::default(),
            page,
        }
    }

    fn session(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<EmulatedSession<R>, Errno>
    where
        R: FileRegistry + Copy,
    {
        let registry = self.registry.on(file).ok_or(Errno::ENODEV)?;
        let id = self.sessions.next().ok_or(Errno::ENOMEM)?;
        Ok(EmulatedSession {
            id,
            registry,
            replay: self.replay.open(group, events, file)?,
            state: State {
                objects: Objects::default(),
                vms: Vms::new(registry.file_vm()),
                last_vm: 0,
                last_queue: 0,
                files: HashMap::new(),
                buffers: self.buffers.clone(),
            },
            exports: self.exports.clone(),
            page: self.page,
        })
    }
}

impl<R: FileRegistry + Copy + Send + Sync + 'static> InProcessExecutor for Emulated<R> {
    fn open_in_process(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.session(group, events, file)?))
    }
}

impl<R: FileRegistry + Copy + Send + Sync + 'static> Executor for Emulated<R> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        self.replay.identity()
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
        Health::Ok
    }

    fn replies(&self) -> bool {
        self.replay.replies()
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        self.exports.release(export)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

struct EmulatedSession<R> {
    id: SessionId,
    registry: R,
    replay: Box<dyn Session>,
    state: State,
    exports: Arc<Exports>,
    page: NonZeroU64,
}

struct State {
    objects: Objects,
    vms: Vms,
    last_vm: u32,
    last_queue: u32,
    files: HashMap<ObjectId, Arc<File>>,
    buffers: Arc<Buffers>,
}

impl<R: Registry + Send> Session for EmulatedSession<R> {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        let state = &mut self.state;
        match request {
            SessionRequest::Call {
                nr, args, segments, ..
            } => match state.call(&self.registry, self.page, nr, args, segments) {
                Some(called) => Ok(SessionReply::Executed(Executed {
                    called,
                    fence: None,
                    banned_queue: None,
                })),
                None => self.replay.run(request),
            },
            SessionRequest::Read(range) => {
                Ok(SessionReply::Bytes(state.objects.read(&InMemory, range)?))
            }
            SessionRequest::Write(changes) => {
                state.objects.write(&InMemory, changes)?;
                Ok(SessionReply::Done)
            }
            SessionRequest::ReadChanged(ranges) => Ok(SessionReply::Changes(
                state.objects.read_changed(&InMemory, ranges)?,
            )),
            SessionRequest::Export(object) => {
                Ok(SessionReply::Exported(state.export(object, &self.exports)?))
            }
            SessionRequest::Import(export) => {
                Ok(SessionReply::Imported(state.import(export, &self.exports)?))
            }
            SessionRequest::DefaultBindQueue(vm) => Ok(SessionReply::DefaultBindQueue(
                state.default_bind_queue(vm)?,
            )),
            SessionRequest::Watch(_)
            | SessionRequest::WatchQueue(_)
            | SessionRequest::WatchFile(_)
            | SessionRequest::CancelWatch { .. }
            | SessionRequest::ExportTimeline
            | SessionRequest::SignalTimeline { .. }
            | SessionRequest::WatchTimeline { .. } => Err(CallError::Refused(Errno::EOPNOTSUPP)),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl<R: Registry + Send> InProcess for EmulatedSession<R> {
    fn bind_memory(&mut self, bind: MemoryBind) -> Result<(), MemoryError> {
        for (index, run) in bind.runs.iter().enumerate() {
            run.check(bind.access, self.page)
                .map_err(|fault| MemoryError::Run { run: index, fault })?;
        }
        Ok(())
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        for (run, access) in call.changes.iter().filter_map(|change| match change {
            MemoryChange::Map { run, access } => Some((run, *access)),
            MemoryChange::Unmap(_) => None,
        }) {
            run.check(access, self.page)
                .map_err(|_| CallError::Refused(Errno::EINVAL))?;
        }
        let called = self
            .state
            .call(&self.registry, self.page, call.nr, call.args, call.segments)
            .ok_or(CallError::Refused(Errno::EOPNOTSUPP))?;
        Ok(Executed {
            called,
            fence: None,
            banned_queue: None,
        })
    }

    fn watch_memory(&mut self, _: Watch, _: MemoryWatch) -> Result<(), CallError> {
        Err(CallError::Refused(Errno::EOPNOTSUPP))
    }

    fn unbind(&mut self, vm: SessionVm, _: u64, _: u64) -> Result<(), MemoryError> {
        self.state
            .vms
            .contains(vm)
            .then_some(())
            .ok_or(MemoryError::UnknownVm(vm))
    }

    fn object_file(&mut self, object: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        let len = self
            .state
            .objects
            .size(object)
            .map_err(|_| ObjectFileError::UnknownObject(object))?;
        let file = self
            .state
            .file(object, len)
            .map_err(ObjectFileError::Offset)?;
        Ok(ObjectFile {
            file,
            offset: 0,
            len,
        })
    }
}

impl State {
    fn default_bind_queue(&mut self, vm: SessionVm) -> Result<QueueId, Errno> {
        let last_queue = &mut self.last_queue;
        self.vms.default_bind_queue(vm, |_| {
            *last_queue = last_queue.checked_add(1).ok_or(Errno::ENOMEM)?;
            QueueId::new(*last_queue).ok_or(Errno::ENOMEM)
        })
    }

    fn file(&mut self, object: ObjectId, len: u64) -> Result<Arc<File>, Errno> {
        if let Some(file) = self.files.get(&object) {
            return Ok(file.clone());
        }
        let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
        let fd = memfd_create("ftlproxy-emulated-object", flags).map_err(wire_errno)?;
        let file = Arc::new(File::from(fd));
        file.set_len(len).map_err(|error| errno(&error))?;
        fcntl_add_seals(&*file, SealFlags::SHRINK).map_err(wire_errno)?;
        let _none_for_a_new_object = self.files.insert(object, file.clone());
        Ok(file)
    }

    fn export(&mut self, object: ObjectId, exports: &Exports) -> Result<ExportId, Errno> {
        let buffer = self.objects.exportable_handle(object)?;
        let (mapping, size) = self.objects.mapping(&InMemory, object)?;
        let file = self.file(object, size)?;
        exports.insert(Export {
            buffer,
            size,
            mapping,
            file,
        })
    }

    fn import(&mut self, export: ExportId, exports: &Exports) -> Result<ObjectId, Errno> {
        let Export {
            buffer,
            size,
            mapping,
            file,
        } = exports.get(export)?;
        if self.objects.has_handle(buffer) {
            return Err(Errno::EEXIST);
        }
        let object = self.objects.insert_imported(buffer, size, Some(mapping))?;
        let _none_for_a_new_object = self.files.insert(object, file);
        Ok(object)
    }

    fn call(
        &mut self,
        registry: &impl Registry,
        page: NonZeroU64,
        nr: u32,
        args: &[u8],
        segments: &[u8],
    ) -> Option<Called<Vec<u8>>> {
        let mut returned = args.to_vec();
        let failed = |errno| {
            Some(Called {
                result: Err(errno),
                args: args.to_vec(),
            })
        };
        for commit in [false, true] {
            let mut sent = segments.to_vec();
            let mut emulate = Emulate {
                state: self,
                segments: Segments::new(&mut sent),
                commit,
                answers: false,
                vm: None,
                page,
            };
            let walk = registry.ioctl::<Emulate<'_, '_>>(nr)?;
            let walked = walk.walk(&mut returned, &mut emulate);
            if !emulate.answers {
                return None;
            }
            if let Err(error) = walked {
                return failed(error.or_size(Errno::EINVAL));
            }
        }
        Some(Called {
            result: Ok(Vec::new()),
            args: returned,
        })
    }
}

struct Emulate<'s, 'g> {
    state: &'s mut State,
    segments: Segments<'g>,
    commit: bool,
    answers: bool,
    vm: Option<SessionVm>,
    page: NonZeroU64,
}

impl Emulate<'_, '_> {
    fn next_segment(&mut self) -> Result<Vec<u8>, Errno> {
        let segment = self.segments.next().ok_or(Errno::EINVAL)?;
        Ok(segment.map_err(|_| Errno::EINVAL)?.to_vec())
    }

    fn is_object_size_of_whole_pages(&self, size: u64) -> bool {
        size.is_multiple_of(self.page.get())
    }

    fn skip_segment(&mut self) -> Result<(), Errno> {
        match self.segments.next() {
            Some(Ok(_)) => Ok(()),
            Some(Err(_)) | None => Err(Errno::EINVAL),
        }
    }

    fn check_work(&self, work: SubmittedWork) -> Result<(), Errno> {
        match (work, work.syncobj_bind_queue()) {
            (SubmittedWork::Exec { .. }, _) => Err(Errno::EOPNOTSUPP),
            (SubmittedWork::Bind { .. }, Some(BindQueue::Default)) => {
                let vm = self.vm.ok_or(Errno::EINVAL)?;
                if self.state.vms.bind_queue(vm).is_some() {
                    Ok(())
                } else {
                    Err(Errno::EINVAL)
                }
            }
            (SubmittedWork::Bind { .. }, Some(BindQueue::Named(_)) | None) => Ok(()),
        }
    }

    fn skip_syncs(&mut self, work: SubmittedWork, counts: &[u32]) -> Result<(), Errno> {
        self.check_work(work)?;
        for &count in counts {
            if count != 0 {
                self.skip_segment()?;
            }
        }
        Ok(())
    }

    fn object(&self, id: u32) -> Result<ObjectId, Errno> {
        let id = ObjectId::new(id).ok_or(Errno::ENOENT)?;
        self.state.objects.handle(id).map(|_| id)
    }

    fn check_object(&self, id: u32) -> Result<(), Errno> {
        self.object(id).map(|_exists| ())
    }

    fn check_vm(&self, vm: SessionVm, missing: Errno) -> Result<(), Errno> {
        self.state.vms.contains(vm).then_some(()).ok_or(missing)
    }

    fn created_vm(&self, id: u32, missing: Errno) -> Result<VmId, Errno> {
        let vm = VmId::new(id).ok_or(missing)?;
        self.check_vm(SessionVm::Created(vm), missing).map(|()| vm)
    }
}

impl Visitor for Emulate<'_, '_> {
    type Error = Errno;

    fn returned<W: Walk>(&mut self, _: &mut W::Struct) -> Result<(), Errno> {
        self.answers = true;
        Err(Errno::EOPNOTSUPP)
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Errno> {
        zero(field)
    }

    fn blob(&mut self, _: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        if len != 0 && dir.returns() {
            return Err(Errno::EOPNOTSUPP);
        }
        if len != 0 && dir.sends() {
            self.skip_segment()?;
        }
        Ok(())
    }

    fn reported_out(&mut self, _: &mut u64, _: &mut u32, _: Report) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        if count == 0 {
            return Ok(());
        }
        if dir.returns() {
            return Err(Errno::EOPNOTSUPP);
        }
        let mut structs = self.next_segment()?;
        walk_each::<W, _>(&mut structs, self).map_err(|error| error.or_size(Errno::EINVAL))
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, count: u32) -> Result<(), Errno> {
        if count == 0 {
            return Ok(());
        }
        let mut structs = self.next_segment()?;
        walk_each::<W, _>(&mut structs, self).map_err(|error| error.or_size(Errno::EINVAL))
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        let mut links = self.next_segment()?;
        walk_each::<L, _>(&mut links, self).map_err(|error| error.or_size(Errno::EINVAL))
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        SyncArray { count, .. }: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        self.skip_syncs(work, &[*count])
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        self.skip_syncs(work, &[*waits.count, *signals.count])
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        self.check_work(work)?;
        if *count != 0 {
            let mut records = self.next_segment()?;
            walk_each_record::<R, _>(&mut records, self, work)
                .map_err(|error| error.or_size(Errno::EINVAL))?;
        }
        Ok(())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Errno> {
        if let Name::VmAttributes { .. } = name {
            return Ok(());
        }
        self.answers = true;
        let commit = self.commit;
        match name {
            Name::NewObject { size, .. } if !self.is_object_size_of_whole_pages(size) => {
                return Err(Errno::EINVAL);
            }
            Name::NewObject {
                vm: Some(vm),
                unknown,
                ..
            } if !commit => {
                let vm = vm.session_vm().ok_or(unknown)?;
                self.check_vm(vm, unknown)?;
            }
            Name::NewObject {
                size,
                vm,
                export_refused,
                ..
            } if commit => {
                let vm = vm.map(|vm| vm.session_vm().ok_or(Errno::EIO)).transpose()?;
                let buffer = self.state.buffers.next()?;
                *field = (self.state.objects)
                    .insert(buffer, size, vm, export_refused)?
                    .get();
            }
            Name::Object => self.check_object(*field)?,
            Name::ClosedObject => {
                // `drm_gem_handle_delete` in drivers/gpu/drm/drm_gem.c of Linux 7.4-rc7 fails an
                // unknown handle with EINVAL, checked 2026-12-15.
                let object = self.object(*field).map_err(|_| Errno::EINVAL)?;
                if commit {
                    self.state.objects.remove(object);
                    drop(self.state.files.remove(&object));
                }
            }
            Name::Vm { unknown } => {
                self.vm = Some(SessionVm::Created(self.created_vm(*field, unknown)?));
            }
            Name::NewVm { completion } if commit => {
                self.state.last_vm = self.state.last_vm.checked_add(1).ok_or(Errno::ENOMEM)?;
                let vm = VmId::new(self.state.last_vm).ok_or(Errno::ENOMEM)?;
                *field = vm.get();
                self.state.vms.add(vm, completion)?;
            }
            Name::ClosedVm { unknown } => {
                let vm = self.created_vm(*field, unknown)?;
                if commit {
                    self.state.vms.remove(vm)?;
                }
            }
            Name::NewObject { .. } | Name::NewVm { .. } | Name::VmAttributes { .. } => {}
            Name::Queue { .. }
            | Name::NewQueue { .. }
            | Name::ClosedQueue { .. }
            | Name::CharacterFile
            | Name::Gpu { .. } => {
                return Err(Errno::EOPNOTSUPP);
            }
        }
        Ok(())
    }

    fn completion(&mut self, vm: VmRef, unknown: Errno) -> Result<Option<Completion>, Errno> {
        self.answers = true;
        let vm = vm.session_vm().ok_or(unknown)?;
        self.state.vms.completion(vm).map(Some).ok_or(unknown)
    }

    fn file_vm(&mut self) -> Result<(), Errno> {
        self.answers = true;
        self.check_vm(SessionVm::OfFile, Errno::EINVAL)?;
        self.vm = Some(SessionVm::OfFile);
        Ok(())
    }

    fn binds(&mut self, object: BoundObject<'_>, _: Binding) -> Result<(), Errno> {
        self.answers = true;
        let owner = match object {
            BoundObject::Handle(0) => None,
            BoundObject::Handle(id) => self.state.objects.vm(self.object(*id)?)?,
            BoundObject::Memory(id) => self.state.objects.vm(self.object(id.get())?)?,
        };
        let vm = self.vm.ok_or(Errno::EINVAL)?;
        if owner.is_some_and(|owner| owner != vm) {
            return Err(Errno::EINVAL);
        }
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Errno> {
        self.answers = true;
        Err(rule.errno())
    }
}

fn zero<T: Field>(field: &T) -> Result<(), Errno> {
    field.is_zero().then_some(()).ok_or(Errno::EINVAL)
}

struct InMemory;

impl DeviceFile for InMemory {
    unsafe fn ioctl(&self, _: u32, _: *mut c_void) -> Result<(), Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

impl Node for InMemory {
    fn map(&self, _: u32, size: u64) -> Result<Arc<dyn Mapped>, Errno> {
        let size = usize::try_from(size).map_err(|_| Errno::ENOMEM)?;
        let mut bytes = Vec::new();
        bytes.try_reserve(size).map_err(|_| Errno::ENOMEM)?;
        bytes.resize(size, 0);
        Ok(Arc::new(Memory(Mutex::new(bytes))))
    }

    fn interrupt(&self, _: RawPthread) -> Result<(), Errno> {
        Ok(())
    }

    fn handle_to_fd(&self, _: u32) -> Result<OwnedFd, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn fd_to_handle(&self, _: BorrowedFd<'_>) -> Result<u32, Errno> {
        Err(Errno::EOPNOTSUPP)
    }

    fn reopen(&self) -> Result<Arc<dyn Node>, Errno> {
        Err(Errno::EOPNOTSUPP)
    }
}

struct Memory(Mutex<Vec<u8>>);

impl Mapped for Memory {
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        let bytes = lock(&self.0);
        let bytes = bytes.get(offset..offset + out.len()).ok_or(Errno::EINVAL)?;
        out.copy_from_slice(bytes);
        Ok(())
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let mut memory = lock(&self.0);
        let target = memory.get_mut(offset..offset + bytes.len());
        target.ok_or(Errno::EINVAL)?.copy_from_slice(bytes);
        Ok(())
    }

    fn address(&self, _: usize) -> u64 {
        0
    }
}
