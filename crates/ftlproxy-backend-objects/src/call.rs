// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::host::HostVendor;
use ftlproxy_core::policy::Policy;
use ftlproxy_core::walk::{
    Binding, BoundObject, Completion, Dir, DriverQueueState, Feature, Field, Ioctl, Link, NO_FILE,
    Name, PartialVisitor, Queue, RecordList, Residence, Rule, SignalSyncs, SubmittedWork,
    SyncArray, Syncs, Visitor, VmRef, WaitSyncs, Walk, WalkError,
};
use ftlproxy_executor::{CallError, Denied, DeniedUse};
use ftlproxy_walk::sent::{self, SentSegments};
use ftlproxy_walk::{Counterpart, walk_each};
use ftlproxy_wire::pages::{Entries, PageRun};
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::{ObjectId, QueueId, SessionVm, VmId};
use ftlproxy_wire::{Errno, SessionId, WireError};
use zerocopy::{FromBytes, IntoBytes};

use super::guest_names::GuestNames;
use super::{CallArgs, Failure, New};
use crate::executor_sessions::Listed;
use crate::usage::Usage;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CallRefs {
    pub objects: Vec<ObjectId>,
    pub queues: Vec<QueueId>,
    pub vms: Vec<VmId>,
}

#[derive(Default)]
pub(super) struct Call {
    pub(super) new: Option<New>,
    pub(super) closed: Option<ObjectId>,
    pub(super) vm: Option<SessionVm>,
    pub(super) binds: Vec<(Option<ObjectId>, Binding)>,
    pub(super) new_queue: Option<(SessionVm, DriverQueueState)>,
    pub(super) closed_queue: Option<QueueId>,
    pub(super) closed_vm: Option<VmId>,
    pub(super) exec: Option<Exec>,
    pub(super) refs: CallRefs,
}

#[derive(Clone, Copy)]
pub(super) struct Exec {
    pub(super) queue: QueueId,
    pub(super) completion: Option<Completion>,
    pub(super) writes_user_fences: Option<bool>,
    pub(super) user_fence: Option<UserFence>,
}

#[derive(Clone, Copy)]
pub(super) struct UserFence {
    pub(super) addr: u64,
    pub(super) value: u64,
}

pub(super) enum Rejected {
    Malformed,
    Refused(Errno),
    Denied(Denied),
}

impl From<WireError> for Rejected {
    fn from(_: WireError) -> Rejected {
        Rejected::Malformed
    }
}

pub(super) enum CallFailure {
    Refused(Errno),
    Denied(Denied),
    Failed(Failure),
}

impl From<Rejected> for CallFailure {
    fn from(rejected: Rejected) -> CallFailure {
        match rejected {
            Rejected::Malformed => CallFailure::Refused(Errno::EINVAL),
            Rejected::Refused(errno) => CallFailure::Refused(errno),
            Rejected::Denied(denied) => CallFailure::Denied(denied),
        }
    }
}

impl From<CallError> for CallFailure {
    fn from(error: CallError) -> CallFailure {
        CallFailure::Failed(Failure::Call(error))
    }
}

impl From<Failure> for CallFailure {
    fn from(failure: Failure) -> CallFailure {
        CallFailure::Failed(failure)
    }
}

impl CallFailure {
    pub(super) fn into_failure(self, registry: &impl HostVendor, nr: u32, args: &[u8]) -> Failure {
        let selector = || registry.selector(nr, args);
        match self {
            CallFailure::Refused(errno) => Failure::Refused {
                nr,
                selector: selector(),
                errno,
            },
            CallFailure::Denied(denied) => Failure::Denied {
                nr,
                selector: selector(),
                denied,
            },
            CallFailure::Failed(failure) => failure,
        }
    }
}

pub(super) struct Sent<'a> {
    policy: &'a dyn Policy,
    usage: &'a Usage,
    listed: &'a Listed,
    segments: Segments<'a>,
    pages: Entries<'a>,
    call: Call,
    check: bool,
    names_files: bool,
}

/// A call as the backend forwards it: the bytes that the guest sent, in which the walk of the call
/// replaced the sessions of the device that fields name with their executor sessions, what the
/// walk read, for a call that the vendor walks, and the call as the guest sent it, for a call that
/// names open files.
pub(super) struct Walked {
    pub(super) call: Option<Call>,
    pub(super) args: Vec<u8>,
    pub(super) segments: Vec<u8>,
    pub(super) guest_names: Option<GuestNames>,
}

impl<'a> Sent<'a> {
    pub(super) fn read(
        registry: &impl HostVendor,
        usage: &'a Usage,
        listed: &'a Listed,
        CallArgs {
            nr,
            args,
            segments,
            pages,
            ..
        }: CallArgs<'a>,
        check: bool,
    ) -> Result<Walked, Rejected> {
        let mut walked = Walked {
            call: None,
            args: args.to_vec(),
            segments: segments.to_vec(),
            guest_names: None,
        };
        let Some(walk) = registry.ioctl::<Sent<'_>>(nr) else {
            return Ok(walked);
        };
        let mut sent = Sent {
            policy: registry,
            usage,
            listed,
            segments: Segments::new(&mut walked.segments),
            pages: Entries::new(pages),
            call: Call::default(),
            check,
            names_files: false,
        };
        let walk = walk.walk(&mut walked.args, &mut sent);
        walk.map_err(|error| error.or_size(Rejected::Malformed))?;
        if sent.pages.next().is_some() || (check && sent.segments.next().is_some()) {
            return Err(Rejected::Malformed);
        }
        if sent.names_files {
            walked.guest_names = Some(GuestNames::new(nr, args, segments));
        }
        walked.call = Some(sent.call);
        Ok(walked)
    }

    fn known_vm(&self, vm: VmRef, unknown: Errno) -> Result<SessionVm, Rejected> {
        vm.session_vm()
            .filter(|&vm| self.usage.has_vm(vm))
            .ok_or(Rejected::Refused(unknown))
    }

    fn runs(&mut self, size: u64) -> Result<Vec<PageRun>, WireError> {
        let runs: Vec<PageRun> = self.pages.next().ok_or(WireError::Truncated)??.collect();
        let len = runs
            .iter()
            .try_fold(0u64, |len, run| len.checked_add(run.len));
        if len != Some(size) {
            return Err(WireError::Malformed);
        }
        Ok(runs)
    }

    fn record_exec(&mut self, work: SubmittedWork) {
        if let SubmittedWork::Exec {
            queue,
            completion,
            writes_user_fences,
            ..
        } = work
        {
            self.call.exec = QueueId::new(queue).map(|queue| Exec {
                queue,
                completion,
                writes_user_fences,
                user_fence: None,
            });
        }
    }

    fn walk_syncs<S: Syncs>(&mut self, count: u32, work: SubmittedWork) -> Result<(), Rejected> {
        if let Some(entries) = sent::syncs(self, count)? {
            let entry_size = size_of::<S::Struct>();
            if entry_size == 0 || !entries.len().is_multiple_of(entry_size) {
                return Err(Rejected::Malformed);
            }
            for chunk in entries.chunks_exact_mut(entry_size) {
                let mut entry =
                    S::Struct::read_from_bytes(chunk).map_err(|_| Rejected::Malformed)?;
                if self.check
                    && let Err(rule) = S::check(&entry, work)
                {
                    self.deny(rule)?;
                }
                self.inline::<S>(&mut entry)?;
                chunk.copy_from_slice(entry.as_bytes());
            }
        }
        Ok(())
    }
}

impl<'a> SentSegments<'a> for Sent<'a> {
    fn next_segment(&mut self) -> Result<&'a mut [u8], Rejected> {
        Ok(self.segments.next().ok_or(WireError::Truncated)??)
    }

    fn not_structs() -> Rejected {
        Rejected::Malformed
    }
}

impl Visitor for Sent<'_> {
    type Error = Rejected;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Rejected> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), Rejected> {
        (!self.check || field.is_zero())
            .then_some(())
            .ok_or(Rejected::Denied(Denied::MustBeZero))
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), Rejected> {
        (!self.check || field.is_zero())
            .then_some(())
            .ok_or(Rejected::Denied(Denied::Reserved))
    }

    fn blob(&mut self, _: &mut u64, len: u32, dir: Dir) -> Result<(), Rejected> {
        sent::blob(self, len, dir)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, dir: Dir) -> Result<(), Rejected> {
        sent::array::<W, _>(self, count, dir)
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, count: u32) -> Result<(), Rejected> {
        sent::pointers::<W, _>(self, count)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Rejected> {
        let links = self.next_segment()?;
        let link_size = size_of::<L::Struct>();
        if link_size == 0 || !links.len().is_multiple_of(link_size) {
            return Err(Rejected::Malformed);
        }
        if self.check && links.len() / link_size > L::MAX_LINKS {
            return Err(Rejected::Refused(Errno::E2BIG));
        }
        walk_each::<L, _>(links, self).map_err(|error| error.or_size(Rejected::Malformed))
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        SyncArray { count, .. }: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Rejected> {
        self.record_exec(work);
        self.walk_syncs::<S>(*count, work)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        work: SubmittedWork,
    ) -> Result<(), Rejected> {
        self.record_exec(work);
        self.walk_syncs::<W>(*waits.count, work)?;
        self.walk_syncs::<S>(*signals.count, work)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Rejected> {
        self.record_exec(work);
        sent::record_list::<R, _>(self, *count, work)
    }

    fn user_fence(&mut self, addr: &mut u64, value: &mut u64) -> Result<(), Rejected> {
        if let Some(exec) = &mut self.call.exec {
            exec.user_fence = Some(UserFence {
                addr: *addr,
                value: *value,
            });
        }
        Ok(())
    }

    fn completion(&mut self, vm: VmRef, unknown: Errno) -> Result<Option<Completion>, Rejected> {
        let vm = self.known_vm(vm, unknown)?;
        Ok(self.usage.vm_completion(vm))
    }

    fn queue(&mut self, queue: u32, _: Errno) -> Result<Option<Queue>, Rejected> {
        Ok(QueueId::new(queue).and_then(|queue| self.usage.queue(queue)))
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Rejected> {
        match name {
            Name::NewObject {
                size,
                residence,
                vm,
                unknown,
                ..
            } => {
                if let Some(vm) = vm {
                    self.known_vm(vm, unknown).map(drop)?;
                }
                self.call.new = Some(match residence {
                    Residence::GuestRam => New::GuestRam {
                        size,
                        runs: self.runs(size)?,
                    },
                    Residence::Host => New::Host { size },
                });
            }
            Name::ClosedObject => self.call.closed = ObjectId::new(*field),
            Name::Vm { .. } => {
                if let Some(id) = VmId::new(*field) {
                    self.call.vm = Some(SessionVm::Created(id));
                    self.call.refs.vms.push(id);
                }
            }
            Name::NewQueue {
                vm, unknown, state, ..
            } => {
                let vm = self.known_vm(vm, unknown)?;
                self.call.new_queue = Some((vm, state));
            }
            Name::ClosedQueue { .. } => self.call.closed_queue = QueueId::new(*field),
            Name::ClosedVm { .. } => self.call.closed_vm = VmId::new(*field),
            Name::Object => {
                if let Some(id) = ObjectId::new(*field) {
                    self.call.refs.objects.push(id);
                }
            }
            Name::Queue { .. } => {
                if let Some(id) = QueueId::new(*field) {
                    self.call.refs.queues.push(id);
                }
            }
            Name::VmAttributes { .. } => {
                if let Some(id) = VmId::new(*field) {
                    self.call.refs.vms.push(id);
                }
            }
            Name::NewVm { .. } | Name::Gpu { .. } => {}
            Name::CharacterFile => {
                self.names_files = true;
                *field = (self.listed)
                    .executor(SessionId(*field))
                    .map_or(NO_FILE, |executor| executor.0);
            }
        }
        Ok(())
    }

    fn file_vm(&mut self) -> Result<(), Rejected> {
        let vm = SessionVm::OfFile;
        if !self.usage.has_vm(vm) {
            return Err(Rejected::Malformed);
        }
        self.call.vm = Some(vm);
        Ok(())
    }

    fn binds(&mut self, object: BoundObject<'_>, binding: Binding) -> Result<(), Rejected> {
        let id = match object {
            BoundObject::Handle(id) => ObjectId::new(*id),
            BoundObject::Memory(id) => Some(ObjectId(id)),
        };
        self.call.binds.push((id, binding));
        Ok(())
    }

    fn uses<F: Feature>(&mut self, used: F) -> Result<(), Rejected> {
        if self.check {
            self.policy
                .check_use(&used)
                .map_err(|denied| Rejected::Denied(Denied::Use(DeniedUse::new(used, denied))))?;
        }
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), Rejected> {
        if self.check {
            Err(Rejected::Denied(Denied::Walk(WalkError::Visitor(rule))))
        } else {
            Ok(())
        }
    }
}

pub(super) struct Returned<'a> {
    counterpart: Counterpart<'a>,
    pub(super) object: Option<ObjectId>,
    pub(super) vm: Option<(VmId, Completion)>,
    pub(super) queue: Option<QueueId>,
}

impl<'a> Returned<'a> {
    pub(super) fn new(returned_args: &'a mut [u8]) -> Returned<'a> {
        Returned {
            counterpart: Counterpart::new(returned_args),
            object: None,
            vm: None,
            queue: None,
        }
    }
}

impl Visitor for Returned<'_> {
    type Error = Errno;

    fn args<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), Errno> {
        self.counterpart.place(s);
        W::walk(s, self)
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Ok(())
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Errno> {
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Errno> {
        Ok(())
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        Ok(())
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Ok(())
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Ok(())
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        Ok(())
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Errno> {
        let value = || self.counterpart.get(field).ok_or(Errno::EIO);
        match name {
            Name::NewObject { .. } => self.object = ObjectId::new(value()?),
            Name::NewVm { completion } => self.vm = VmId::new(value()?).map(|vm| (vm, completion)),
            Name::NewQueue { .. } => self.queue = QueueId::new(value()?),
            _ => {}
        }
        Ok(())
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Ok(())
    }
}

pub(super) fn write_new_object_id(
    create: &Ioctl<NewObjectId>,
    args: &mut [u8],
    id: ObjectId,
) -> Result<(), Errno> {
    let mut new = NewObjectId { id, named: false };
    create.walk(args, &mut new).map_err(|_| Errno::EINVAL)?;
    if new.named { Ok(()) } else { Err(Errno::EIO) }
}

pub(super) struct NewObjectId {
    id: ObjectId,
    named: bool,
}

impl PartialVisitor for NewObjectId {
    type Error = &'static dyn Rule;

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), &'static dyn Rule> {
        if let Name::NewObject { .. } = name {
            *field = self.id.get();
            self.named = true;
        }
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), &'static dyn Rule> {
        Err(rule)
    }
}

#[cfg(test)]
mod tests;
