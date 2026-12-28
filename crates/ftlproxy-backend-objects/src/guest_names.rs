// SPDX-License-Identifier: GPL-3.0-only

//! The open files that the guest names in a call, in what the call returns to the guest.
//!
//! The walk of a call by the backend crosses each field that names an open file of a character
//! device as the executor session of the file, and the executor returns those fields as it got
//! them. The guest knows the sessions of its device alone, so the backend puts the values of the
//! guest back into the returned argument struct and into the arrays that return.

use ftlproxy_core::walk::{
    Dir, Field, Link, Name, RecordList, Registry, Rule, SignalSyncs, SubmittedWork, SyncArray,
    Visitor, WaitSyncs, Walk,
};
use ftlproxy_executor::{CallError, CallOutcome};
use ftlproxy_walk::sent::{self, SentSegments};
use ftlproxy_walk::{Counterpart, restore_sent_fields, walk_each};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::Segments;
use ftlproxy_wire::session::Executed;
use zerocopy::FromBytes;

/// A call as the guest sent it, whose fields name open files of the guest.
pub(super) struct GuestNames {
    nr: u32,
    args: Vec<u8>,
    segments: Vec<u8>,
}

impl GuestNames {
    pub(super) fn new(nr: u32, args: &[u8], segments: &[u8]) -> GuestNames {
        GuestNames {
            nr,
            args: args.to_vec(),
            segments: segments.to_vec(),
        }
    }

    /// The outcome `outcome` of the call, whose executed call has the values of the guest back in
    /// the fields that name open files, once the call ran.
    ///
    /// # Errors
    ///
    /// Fails with [`CallError::Refused`] with `EIO` for a returned call that does not match the walk
    /// of the call.
    pub(super) fn restore_in<R: Registry + Send + 'static>(
        self,
        registry: R,
        outcome: CallOutcome,
    ) -> Result<CallOutcome, CallError> {
        Ok(match outcome {
            CallOutcome::Ready(mut executed) => {
                self.restore(&registry, &mut executed)?;
                CallOutcome::Ready(executed)
            }
            CallOutcome::DeferredBind { mut executed, bind } => {
                self.restore(&registry, &mut executed)?;
                CallOutcome::DeferredBind { executed, bind }
            }
            CallOutcome::Concurrent(pending) => {
                CallOutcome::Concurrent(pending.map_executed(move |mut executed| {
                    self.restore(&registry, &mut executed)?;
                    Ok(executed)
                }))
            }
        })
    }

    fn restore(
        mut self,
        registry: &impl Registry,
        executed: &mut Executed<Vec<u8>>,
    ) -> Result<(), Errno> {
        let walk = registry.ioctl::<Restore<'_>>(self.nr).ok_or(Errno::EIO)?;
        let called = &mut executed.called;
        let mut restore = Restore {
            returned_args: Counterpart::new(&mut called.args),
            sent: Segments::new(&mut self.segments),
            returned: called.result.as_mut().ok().map(|list| Segments::new(list)),
        };
        walk.walk(&mut self.args, &mut restore)
            .map_err(|_| Errno::EIO)
    }
}

/// The walk of a call as the guest sent it over what the call returned: the returned argument
/// struct, the segments that the guest sent and the segments that the call returned, which a
/// failed call has none of.
struct Restore<'a> {
    returned_args: Counterpart<'a>,
    sent: Segments<'a>,
    returned: Option<Segments<'a>>,
}

impl<'a> Restore<'a> {
    fn sent_segment(&mut self) -> Result<&'a mut [u8], Errno> {
        self.sent.next().ok_or(Errno::EIO)?.map_err(|_| Errno::EIO)
    }

    fn returned_segment(&mut self) -> Result<Option<&'a mut [u8]>, Errno> {
        let Some(returned) = &mut self.returned else {
            return Ok(None);
        };
        let segment = returned.next().ok_or(Errno::EIO)?;
        segment.map(Some).map_err(|_| Errno::EIO)
    }

    fn skip_returned(&mut self) -> Result<(), Errno> {
        match self.returned.as_mut().map(Iterator::next) {
            None | Some(Some(Ok(_))) => Ok(()),
            Some(Some(Err(_)) | None) => Err(Errno::EIO),
        }
    }

    fn walk_nested_syncs<S: Walk>(&mut self, count: u32) -> Result<(), Errno> {
        let Some(entries) = sent::syncs(self, count)? else {
            return Ok(());
        };
        walk_each::<S, _>(entries, &mut SkipNested(self)).map_err(|_| Errno::EIO)
    }
}

impl<'a> SentSegments<'a> for Restore<'a> {
    fn next_segment(&mut self) -> Result<&'a mut [u8], Errno> {
        self.sent_segment()
    }

    fn not_structs() -> Errno {
        Errno::EIO
    }
}

struct SkipNested<'a, 'b>(&'b mut Restore<'a>);

impl<'a> SentSegments<'a> for SkipNested<'a, '_> {
    fn next_segment(&mut self) -> Result<&'a mut [u8], Errno> {
        self.0.sent_segment()
    }

    fn not_structs() -> Errno {
        Errno::EIO
    }
}

impl Visitor for SkipNested<'_, '_> {
    type Error = Errno;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Errno> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), Errno> {
        Ok(())
    }

    fn blob(&mut self, _: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        self.0.blob(&mut 0, len, dir)
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        if count == 0 {
            return Ok(());
        }
        if dir.sends() {
            sent::array::<W, _>(self, count, Dir::In)?;
        }
        if dir.returns() {
            self.0.skip_returned()?;
        }
        Ok(())
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, count: u32) -> Result<(), Errno> {
        sent::pointers::<W, _>(self, count)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        let links = self.next_segment()?;
        walk_each::<L, _>(links, self).map_err(|_| Errno::EIO)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        SyncArray { count, .. }: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.0.walk_nested_syncs::<S>(*count)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.0.walk_nested_syncs::<W>(*waits.count)?;
        self.0.walk_nested_syncs::<S>(*signals.count)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        sent::record_list::<R, _>(self, *count, work)
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Ok(())
    }
}

impl Visitor for Restore<'_> {
    type Error = Errno;

    fn args<W: Walk>(&mut self, s: &mut W::Struct) -> Result<(), Errno> {
        self.returned_args.place(s);
        W::walk(s, self)
    }

    fn returned<W: Walk>(&mut self, out: &mut W::Struct) -> Result<(), Errno> {
        W::walk(out, self)?;
        if self.returned.is_some() {
            self.returned_args.hold(out).ok_or(Errno::EIO)?;
        }
        Ok(())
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

    fn blob(&mut self, _: &mut u64, len: u32, dir: Dir) -> Result<(), Errno> {
        if len != 0 && dir.sends() {
            self.sent_segment().map(drop)?;
        }
        if len != 0 && dir.returns() {
            self.skip_returned()?;
        }
        Ok(())
    }

    fn array<W: Walk>(&mut self, _: &mut u64, count: u32, dir: Dir) -> Result<(), Errno> {
        if count == 0 {
            return Ok(());
        }
        let sent = dir.sends().then(|| self.sent_segment()).transpose()?;
        let returned = if dir.returns() {
            self.returned_segment()?
        } else {
            None
        };
        if let Some(sent) = sent.as_deref() {
            let mut copy = sent.to_vec();
            walk_each::<W, _>(&mut copy, &mut SkipNested(self)).map_err(|_| Errno::EIO)?;
        }
        let (Some(sent), Some(returned)) = (sent, returned) else {
            return Ok(());
        };
        restore_sent_fields::<W>(returned, |offset| {
            u32::read_from_prefix(sent.get(offset..)?)
                .ok()
                .map(|(value, _)| value)
        })
        .map_err(|_| Errno::EIO)
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, count: u32) -> Result<(), Errno> {
        sent::pointers::<W, _>(&mut SkipNested(self), count)
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Errno> {
        let links = self.sent_segment()?;
        walk_each::<L, _>(links, &mut SkipNested(self)).map_err(|_| Errno::EIO)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        SyncArray { count, .. }: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.walk_nested_syncs::<S>(*count)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Errno> {
        self.walk_nested_syncs::<W>(*waits.count)?;
        self.walk_nested_syncs::<S>(*signals.count)
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        count: &mut u32,
        work: SubmittedWork,
    ) -> Result<(), Errno> {
        sent::record_list::<R, _>(&mut SkipNested(self), *count, work)
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), Errno> {
        if matches!(name, Name::CharacterFile) {
            self.returned_args.copy(field).ok_or(Errno::EIO)?;
        }
        Ok(())
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Errno> {
        Ok(())
    }
}
