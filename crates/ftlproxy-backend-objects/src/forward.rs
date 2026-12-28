// SPDX-License-Identifier: GPL-3.0-only

use std::collections::hash_map::Entry;
use std::mem;

use ftlproxy_core::host::HostVendor;
use ftlproxy_core::walk::{Backing, Binding};
use ftlproxy_executor::{
    BindCall, CallError, CallOutcome, DeferredBind, GpuAccess, InProcess, MemoryBind, MemoryChange,
    MemoryError, MemoryRun, PendingCall,
};
use ftlproxy_log::RecordedId;
use ftlproxy_residency::{ExecutorForm, Resident};
use ftlproxy_wire::session::{Executed, ObjectId, QueueId, SessionEvent, SessionVm, VmId};
use ftlproxy_wire::{Called, Errno};
use vm_memory::GuestMemoryMmap;

use super::call::{Call, CallFailure, CallRefs, NewObjectId, Returned, Sent, write_new_object_id};
use super::completions::cancel_ended;
use super::usage::Usage;
use super::{BindContext, Failure, Objects, Rewritten, SessionOps};

pub struct CallArgs<'a> {
    pub nr: u32,
    pub args: &'a [u8],
    pub segments: &'a [u8],
    pub pages: &'a mut [u8],
    pub max_return_segments: u32,
}

#[derive(Clone, Copy)]
struct ForwardCall<'a> {
    nr: u32,
    args: &'a [u8],
    segments: &'a [u8],
    max_return_segments: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainTarget {
    Binds,
    Object(ObjectId),
    Vm(VmId),
    Queue(QueueId),
}

pub enum Forwarded {
    Ready {
        executed: Executed<Vec<u8>>,
        ended: Vec<SessionEvent>,
    },
    DeferredBind {
        executed: Executed<Vec<u8>>,
        ended: Vec<SessionEvent>,
        bind: DeferredBind,
    },
    Concurrent {
        call: PendingCall,
        refs: CallRefs,
    },
}

#[derive(Clone, Copy)]
struct Completed<'a> {
    nr: u32,
    sent_args: &'a [u8],
    executed: &'a Executed<Vec<u8>>,
}

impl<R: HostVendor, S: SessionOps + ?Sized> Objects<R, S> {
    /// # Errors
    ///
    /// Fails with a [`Failure`] naming the cause.
    pub fn call(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        call: CallArgs<'_>,
        drain: impl FnMut(DrainTarget) -> Result<(), CallError>,
    ) -> Result<Forwarded, Failure> {
        let nr = call.nr;
        let args = call.args;
        self.try_call(session, memory, call, drain)
            .map_err(|failure| failure.into_failure(&self.registry, nr, args))
    }

    fn try_call(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        sent: CallArgs<'_>,
        mut drain: impl FnMut(DrainTarget) -> Result<(), CallError>,
    ) -> Result<Forwarded, CallFailure> {
        let nr = sent.nr;
        let max_return_segments = sent.max_return_segments;
        let walked = Sent::read(
            &self.registry,
            &self.usage,
            &self.listed,
            sent,
            self.bind.is_some(),
        )?;
        let (args, segments) = (&*walked.args, &*walked.segments);
        let forward = ForwardCall {
            nr,
            args,
            segments,
            max_return_segments,
        };
        let Some(mut call) = walked.call else {
            let outcome = session.call_deferred_bounded(nr, args, segments, max_return_segments)?;
            return Ok(forwarded_unwalked(outcome));
        };
        let new = call.new.take();
        let mut new = new
            .map(|new| self.residency.resident(new, memory))
            .transpose()
            .map_err(CallFailure::Refused)?;
        let guest_pages = new
            .as_mut()
            .is_some_and(|new| matches!(new.executor_form(), ExecutorForm::GuestPages(_)));
        if guest_pages && self.bind.is_none() {
            return Err(CallFailure::Refused(Errno::EINVAL));
        }
        self.write_used(session, memory, &call)?;
        let outcome = if guest_pages {
            CallOutcome::Ready(
                self.create_guest_object(nr, args)
                    .map_err(CallFailure::Refused)?,
            )
        } else if call.vm.is_some() && self.bind.is_some() {
            self.rewritten_bind(session, memory, forward, &call)?
        } else if let Some(id) = call.closed.filter(|&id| self.guest_object(id)) {
            drain(DrainTarget::Binds)?;
            drain(DrainTarget::Object(id))?;
            CallOutcome::Ready(self.close_guest_object(session, args, id)?)
        } else {
            if let Some(id) = call.closed {
                drain(DrainTarget::Object(id))?;
            }
            if let Some(vm) = call.closed_vm {
                drain(DrainTarget::Binds)?;
                drain(DrainTarget::Vm(vm))?;
            }
            if let Some(queue) = call.closed_queue {
                drain(DrainTarget::Binds)?;
                drain(DrainTarget::Queue(queue))?;
            }
            self.forward_call(session, forward, &call)?
        };
        let outcome = match walked.guest_names {
            Some(names) => names.restore_in(self.registry, outcome)?,
            None => outcome,
        };
        let (executed, deferred_bind) = match outcome {
            CallOutcome::Ready(executed) => (executed, None),
            CallOutcome::DeferredBind { executed, bind } => (executed, Some(bind)),
            CallOutcome::Concurrent(pending) => {
                return Ok(Forwarded::Concurrent {
                    call: pending,
                    refs: call.refs,
                });
            }
        };
        let ended = match executed.called.result {
            Ok(_) => self.record(
                session,
                memory,
                Completed {
                    nr,
                    sent_args: args,
                    executed: &executed,
                },
                call,
                new,
            )?,
            Err(_) => Vec::new(),
        };
        Ok(match deferred_bind {
            Some(bind) => Forwarded::DeferredBind {
                executed,
                ended,
                bind,
            },
            None => Forwarded::Ready { executed, ended },
        })
    }

    fn create_guest_object(&mut self, nr: u32, args: &[u8]) -> Result<Executed<Vec<u8>>, Errno> {
        let id = self.allocate_object()?;
        let mut args = args.to_vec();
        let create = self.registry.ioctl::<NewObjectId>(nr).ok_or(Errno::EIO)?;
        write_new_object_id(&create, &mut args, id)?;
        Ok(Executed {
            called: Called {
                result: Ok(Vec::new()),
                args,
            },
            fence: None,
            banned_queue: None,
        })
    }

    pub(super) fn allocate_object(&mut self) -> Result<ObjectId, Errno> {
        let first = self.next_object;
        loop {
            let id = ObjectId::new(self.next_object).ok_or(Errno::ENOMEM)?;
            self.next_object = self.next_object.checked_sub(1).unwrap_or(u32::MAX);
            if !self.residents.contains_key(&id) {
                return Ok(id);
            }
            if self.next_object == first {
                return Err(Errno::ENOMEM);
            }
        }
    }

    fn guest_object(&mut self, id: ObjectId) -> bool {
        self.residents
            .get_mut(&id)
            .is_some_and(|resident| matches!(resident.executor_form(), ExecutorForm::GuestPages(_)))
    }

    fn rewritten_bind(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        forward: ForwardCall<'_>,
        call: &Call,
    ) -> Result<CallOutcome, CallFailure> {
        let vm = call.vm.ok_or(CallFailure::Refused(Errno::EINVAL))?;
        let bind = self
            .bind
            .as_ref()
            .ok_or(CallFailure::Refused(Errno::EINVAL))?;
        let context = BindContext {
            recorded: &call.binds,
            memory,
            usage: &self.usage,
            residents: &mut self.residents,
        };
        let rewritten = bind
            .rewrite(forward.args, forward.segments, vm, context)
            .map_err(CallFailure::Refused)?;
        let reserved = match &rewritten {
            Rewritten::Ioctl { .. } => call.binds.len(),
            Rewritten::MemoryOnly { changes, .. } => {
                let unmaps = changes
                    .iter()
                    .filter(|change| matches!(change, MemoryChange::Unmap(_)))
                    .count();
                call.binds
                    .len()
                    .checked_add(unmaps)
                    .ok_or(CallFailure::Refused(Errno::ENOMEM))?
            }
        };
        self.usage
            .reserve(vm, reserved)
            .map_err(|_| CallFailure::Refused(Errno::ENOMEM))?;
        let in_process = session.in_process();
        let in_process = in_process.ok_or(CallFailure::Refused(Errno::EINVAL))?;
        match rewritten {
            Rewritten::Ioctl {
                args,
                segments,
                changes,
            } => {
                let bind = BindCall {
                    nr: forward.nr,
                    vm,
                    changes,
                    args: &args,
                    segments: &segments,
                    max_return_segments: forward.max_return_segments,
                };
                Ok(in_process.bind_call_deferred(bind)?)
            }
            Rewritten::MemoryOnly { args, changes } => {
                apply_memory_changes(in_process, &mut self.usage, vm, args, changes)
            }
        }
    }

    fn close_guest_object(
        &mut self,
        session: &mut S,
        args: &[u8],
        id: ObjectId,
    ) -> Result<Executed<Vec<u8>>, CallFailure> {
        session.drain_binds()?;
        for (vm, range) in self.usage.every_mapping_of(id) {
            session
                .in_process()
                .ok_or(CallFailure::Refused(Errno::EINVAL))?
                .unbind(vm, range.start, range.end - range.start)
                .map_err(|_| CallError::Lost)?;
        }
        self.usage.remove_object(id);
        self.remove(session, id)?;
        Ok(Executed {
            called: Called {
                result: Ok(Vec::new()),
                args: args.to_vec(),
            },
            fence: None,
            banned_queue: None,
        })
    }

    fn write_used(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        call: &Call,
    ) -> Result<(), CallError> {
        if self.synced == 0 {
            return Ok(());
        }
        let mapped = call.binds.iter().filter(|(_, binding)| {
            matches!(
                binding,
                Binding::Map {
                    backing: Backing::Object { .. },
                    ..
                }
            )
        });
        let mut used: Vec<ObjectId> = mapped.filter_map(|(object, _)| *object).collect();
        if let Some(exec) = call.exec {
            used.extend(self.usage.used_by_exec(exec.queue));
        }
        self.write_back(session, memory, used)
    }

    fn forward_call(
        &mut self,
        session: &mut S,
        forward: ForwardCall<'_>,
        call: &Call,
    ) -> Result<CallOutcome, CallFailure> {
        if let Some(vm) = call.vm {
            let reserved = self.usage.reserve(vm, call.binds.len());
            reserved.map_err(|_| CallFailure::Refused(Errno::ENOMEM))?;
        }
        let outcome = session.call_deferred_bounded(
            forward.nr,
            forward.args,
            forward.segments,
            forward.max_return_segments,
        );
        if let Some(id) = call.closed {
            self.remove(session, id)?;
        }
        Ok(outcome?)
    }

    fn record(
        &mut self,
        session: &mut S,
        memory: &GuestMemoryMmap,
        completed: Completed<'_>,
        call: Call,
        new: Option<Box<dyn Resident>>,
    ) -> Result<Vec<SessionEvent>, CallFailure> {
        let Completed {
            nr,
            sent_args,
            executed,
        } = completed;
        let mut returned_bytes = executed.called.args.clone();
        let mut returned = Returned::new(&mut returned_bytes);
        if call.exec.is_none() {
            let created = self.registry.ioctl::<Returned<'_>>(nr);
            let created = created.ok_or(CallFailure::Refused(Errno::EIO))?;
            created
                .walk(&mut sent_args.to_vec(), &mut returned)
                .map_err(|_| CallFailure::Refused(Errno::EIO))?;
        }
        let diverged = |created| Failure::RecordsDiverged { nr, created };
        if let (Some(resident), Some(id)) = (new, returned.object) {
            let Entry::Vacant(vacant) = self.residents.entry(id) else {
                return Err(diverged(RecordedId::Object(id.get())).into());
            };
            let resident = vacant.insert(resident);
            self.synced += usize::from(resident.synced().is_some());
            self.sync_event_routing();
        }
        if let Some((vm, completion)) = returned.vm {
            self.usage.add_vm(vm, completion).map_err(diverged)?;
        }
        if let (Some(queue), Some((vm, state))) = (returned.queue, call.new_queue) {
            self.usage.add_queue(queue, vm, state).map_err(diverged)?;
        }
        if let Some(vm) = call.closed_vm {
            self.usage.remove_vm(vm);
        }
        if let Some(vm) = call.vm {
            self.usage.bound(vm, call.binds);
        }
        if let Some(exec) = call.exec {
            self.submitted(session, exec, executed.fence)?;
            self.sync_event_routing();
        }
        let Some(queue) = call.closed_queue else {
            return Ok(Vec::new());
        };
        let completions = self.watches.end_completions(queue, ..);
        let guest = self.watches.end_guest_on(queue);
        let watches = guest.iter().map(|&(id, _)| id);
        cancel_ended(session.as_session(), completions.into_iter().chain(watches))?;
        let changed = self.usage.remove_queue(queue);
        self.read_back(session, memory, changed)?;
        self.sync_event_routing();
        let failed = |(_, watch)| SessionEvent::WatchFired {
            watch,
            result: Err(Errno::EIO),
        };
        Ok(guest.into_iter().map(failed).collect())
    }

    fn remove(&mut self, session: &mut S, object: ObjectId) -> Result<(), Failure> {
        if let Some(mut resident) = self.residents.remove(&object) {
            self.synced -= usize::from(resident.synced().is_some());
            self.sync_event_routing();
            if let Some(region) = &self.region {
                region.unmap(object);
            }
        }
        let ended = self.watches.end_completions_in(object);
        cancel_ended(session.as_session(), ended)
    }
}

fn forwarded_unwalked(outcome: CallOutcome) -> Forwarded {
    match outcome {
        CallOutcome::Ready(executed) => Forwarded::Ready {
            executed,
            ended: Vec::new(),
        },
        CallOutcome::DeferredBind { executed, bind } => Forwarded::DeferredBind {
            executed,
            ended: Vec::new(),
            bind,
        },
        CallOutcome::Concurrent(call) => Forwarded::Concurrent {
            call,
            refs: CallRefs::default(),
        },
    }
}

fn apply_memory_changes(
    in_process: &mut dyn InProcess,
    usage: &mut Usage,
    vm: SessionVm,
    args: Vec<u8>,
    changes: Vec<MemoryChange>,
) -> Result<CallOutcome, CallFailure> {
    let mut pending: Option<(GpuAccess, Vec<MemoryRun>)> = None;
    for change in changes {
        match change {
            MemoryChange::Map { run, access } => match &mut pending {
                Some((pending_access, runs)) if *pending_access == access => runs.push(run),
                Some(slot) => {
                    let (pending_access, runs) = mem::replace(slot, (access, vec![run]));
                    if let Err(error) = in_process.bind_memory(MemoryBind {
                        vm,
                        runs,
                        access: pending_access,
                    }) {
                        return memory_error_outcome(error, args);
                    }
                }
                None => pending = Some((access, vec![run])),
            },
            MemoryChange::Unmap(span) => {
                if let Some((access, runs)) = pending.take()
                    && let Err(error) = in_process.bind_memory(MemoryBind { vm, runs, access })
                {
                    return memory_error_outcome(error, args);
                }
                let Some(len) = span.end.checked_sub(span.start) else {
                    return memory_error_outcome(MemoryError::UnbindRange, args);
                };
                if let Err(error) = in_process.unbind(vm, span.start, len) {
                    return memory_error_outcome(error, args);
                }
                usage.bound(
                    vm,
                    vec![(
                        None,
                        Binding::Unmap {
                            addr: span.start,
                            range: len,
                        },
                    )],
                );
            }
        }
    }
    if let Some((access, runs)) = pending
        && let Err(error) = in_process.bind_memory(MemoryBind { vm, runs, access })
    {
        return memory_error_outcome(error, args);
    }
    Ok(CallOutcome::Ready(Executed {
        called: Called {
            result: Ok(Vec::new()),
            args,
        },
        fence: None,
        banned_queue: None,
    }))
}

fn memory_error_outcome(error: MemoryError, args: Vec<u8>) -> Result<CallOutcome, CallFailure> {
    let Some(errno) = error.refused_errno() else {
        return Err(CallFailure::from(CallError::Lost));
    };
    Ok(CallOutcome::Ready(Executed {
        called: Called {
            result: Err(errno),
            args,
        },
        fence: None,
        banned_queue: None,
    }))
}
