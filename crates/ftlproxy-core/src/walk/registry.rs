// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::convert::Infallible;
use core::ops::RangeInclusive;

use ftlproxy_uapi::drm::_IOC_SIZEMASK;
use ftlproxy_uapi::{ioc_nr, ioc_resized, ioc_size};
use zerocopy::{FromBytes, IntoBytes};

use super::{
    Completion, Dir, Field, Link, PayloadWalk, RecordList, Report, Rule, SignalSyncs,
    SubmittedWork, SyncArray, Visitor, WaitSyncs, Walk,
};

/// What a call does: the number of its ioctl, and the sub-operation it selects if the ioctl has
/// several.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operation {
    /// The ioctl number.
    pub nr: u32,
    /// The sub-operation, from [`Walk::selector`].
    pub selector: Option<u32>,
}

/// Why the walk of the argument bytes of a call stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkError<E> {
    /// The ioctl does not accept the number of argument bytes of the call.
    Length(UnacceptedLength),
    /// The bytes of a struct or of an array of structs have a length that does not fit the struct.
    Size {
        /// The size of the struct.
        struct_size: usize,
        /// The length of the bytes.
        got: usize,
    },
    /// The visitor stopped the walk.
    Visitor(E),
}

impl<E> WalkError<E> {
    /// The error that the visitor returned, or `size` for bytes with a length that the ioctl or
    /// the struct does not accept.
    pub fn or_size(self, size: E) -> E {
        match self {
            WalkError::Length(_) | WalkError::Size { .. } => size,
            WalkError::Visitor(error) => error,
        }
    }
}

/// A number of argument bytes that an ioctl does not accept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnacceptedLength {
    /// The fewest argument bytes that the ioctl accepts.
    pub min: usize,
    /// The most argument bytes that the ioctl accepts.
    pub max: usize,
    /// The number of argument bytes of the call.
    pub got: usize,
}

impl UnacceptedLength {
    fn new(accepted: &RangeInclusive<usize>, got: usize) -> UnacceptedLength {
        UnacceptedLength {
            min: *accepted.start(),
            max: *accepted.end(),
            got,
        }
    }
}

/// The ioctls of a driver that cross to the host, each with the walk of its argument struct.
pub trait Registry {
    /// The ioctl with the number `nr`, with its walk run by visitors of type `V`, if it is
    /// registered.
    fn ioctl<V: Visitor>(&self, nr: u32) -> Option<Ioctl<V>>;

    /// What the call of ioctl `nr` with the argument bytes `args` does, if `nr` is registered.
    fn operation(&self, nr: u32, args: &[u8]) -> Option<Operation> {
        self.ioctl::<Infallible>(nr)
            .map(|ioctl| ioctl.operation(args))
    }

    /// The sub-operation that the call of ioctl `nr` with the argument bytes `args` selects, if
    /// `nr` is registered and its walk has one.
    fn selector(&self, nr: u32, args: &[u8]) -> Option<u32> {
        self.operation(nr, args)
            .and_then(|operation| operation.selector)
    }

    /// How many argument bytes the callee uses for ioctl `nr`, if `nr` is registered.
    fn argument_size(&self, nr: u32) -> Option<ArgumentSize> {
        self.ioctl::<Infallible>(nr)
            .map(|ioctl| ioctl.argument_size())
    }

    /// How the work of the implicit VM that every open DRM file of the driver owns completes,
    /// for a driver whose queues and binds use that VM: `None` for a driver whose files have VMs
    /// that ioctls create only. A file whose driver has none refuses every call that names it.
    fn file_vm(&self) -> Option<Completion> {
        None
    }
}

impl Visitor for Infallible {
    type Error = Infallible;

    fn returned<W: Walk>(&mut self, _: &mut W::Struct) -> Result<(), Infallible> {
        match *self {}
    }

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), Infallible> {
        match *self {}
    }

    fn deadline(&mut self, _: &mut u64) -> Result<(), Infallible> {
        match *self {}
    }

    fn must_be_zero<T: Field>(&mut self, _: &T) -> Result<(), Infallible> {
        match *self {}
    }

    fn reserved<T: Field>(&mut self, _: &T) -> Result<(), Infallible> {
        match *self {}
    }

    fn blob(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Infallible> {
        match *self {}
    }

    fn reported_out(&mut self, _: &mut u64, _: &mut u32, _: Report) -> Result<(), Infallible> {
        match *self {}
    }

    fn array<W: Walk>(&mut self, _: &mut u64, _: u32, _: Dir) -> Result<(), Infallible> {
        match *self {}
    }

    fn pointers<W: Walk>(&mut self, _: &mut u64, _: u32) -> Result<(), Infallible> {
        match *self {}
    }

    fn chain<L: Link>(&mut self, _: &mut u64) -> Result<(), Infallible> {
        match *self {}
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Infallible> {
        match *self {}
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        _: SyncArray<'_>,
        _: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), Infallible> {
        match *self {}
    }

    fn record_list<R: RecordList>(
        &mut self,
        _: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), Infallible> {
        match *self {}
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), Infallible> {
        match *self {}
    }
}

/// How many argument bytes the callee uses for an ioctl.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgumentSize {
    /// The size of the argument struct, which the command of the ioctl encodes.
    Struct,
    /// As many bytes as the command of the call encodes, at least the size of the argument
    /// struct: first the struct, then a payload.
    CallerSized,
}

/// A registered ioctl, with its walk run by visitors of type `V`.
pub struct Ioctl<V: Visitor> {
    cmd: u32,
    size: ArgumentSize,
    walk: WalkArgs<V>,
    select: fn(&[u8]) -> Option<u32>,
}

type WalkArgs<V> = fn(&mut [u8], &mut V) -> Result<(), WalkError<<V as Visitor>::Error>>;

impl<V: Visitor> Ioctl<V> {
    /// The ioctl with the command `CMD`. `W` walks the argument struct. A struct of a size other
    /// than the one `CMD` encodes does not compile.
    #[must_use]
    pub const fn new<W: Walk, const CMD: u32>() -> Ioctl<V> {
        const { assert!(size_of::<W::Struct>() == ioc_size(CMD)) };
        Ioctl {
            cmd: CMD,
            size: ArgumentSize::Struct,
            walk: walk_struct::<W, V>,
            select: select::<W>,
        }
    }

    /// The ioctl with the command `CMD` and the argument size [`ArgumentSize::CallerSized`]. `W`
    /// walks the argument struct and checks the payload. A struct of a size other than the one
    /// `CMD` encodes does not compile.
    #[must_use]
    pub const fn caller_sized<W: PayloadWalk, const CMD: u32>() -> Ioctl<V> {
        const { assert!(size_of::<W::Struct>() == ioc_size(CMD)) };
        Ioctl {
            cmd: CMD,
            size: ArgumentSize::CallerSized,
            walk: walk_struct_and_payload::<W, V>,
            select: select::<W>,
        }
    }

    /// The number of the ioctl.
    #[must_use]
    pub const fn nr(&self) -> u32 {
        ioc_nr(self.cmd)
    }

    /// How many argument bytes the callee uses.
    #[must_use]
    pub const fn argument_size(&self) -> ArgumentSize {
        self.size
    }

    /// What the call with the argument bytes `args` does. The selector is `None` when the ioctl
    /// does not accept the length of `args`.
    #[must_use]
    pub fn operation(&self, args: &[u8]) -> Operation {
        let accepted = self.accepted_lengths().contains(&args.len());
        Operation {
            nr: self.nr(),
            selector: if accepted { (self.select)(args) } else { None },
        }
    }

    /// The command for a call with `len` argument bytes, which encodes that length.
    ///
    /// # Errors
    ///
    /// Fails when the ioctl does not accept `len` argument bytes.
    pub fn command(&self, len: usize) -> Result<u32, UnacceptedLength> {
        let accepted = self.accepted_lengths();
        match ioc_resized(self.cmd, len) {
            Some(cmd) if accepted.contains(&len) => Ok(cmd),
            _ => Err(UnacceptedLength::new(&accepted, len)),
        }
    }

    /// Walks the argument bytes `args` with the visitor `v`.
    ///
    /// # Errors
    ///
    /// Fails with [`WalkError::Length`] when the ioctl does not accept the length of `args`, or
    /// with the error that `v` returns.
    pub fn walk(&self, args: &mut [u8], v: &mut V) -> Result<(), WalkError<V::Error>> {
        let accepted = self.accepted_lengths();
        if !accepted.contains(&args.len()) {
            return Err(WalkError::Length(UnacceptedLength::new(
                &accepted,
                args.len(),
            )));
        }
        (self.walk)(args, v)
    }

    fn accepted_lengths(&self) -> RangeInclusive<usize> {
        let struct_size = ioc_size(self.cmd);
        match self.size {
            ArgumentSize::Struct => struct_size..=struct_size,
            ArgumentSize::CallerSized => struct_size..=LARGEST_ARGUMENT_SIZE,
        }
    }
}

const LARGEST_ARGUMENT_SIZE: usize = _IOC_SIZEMASK as usize;

fn select<W: Walk>(args: &[u8]) -> Option<u32> {
    W::selector(&W::Struct::read_from_prefix(args).ok()?.0)
}

fn walk_struct<W: Walk, V: Visitor>(args: &mut [u8], v: &mut V) -> Result<(), WalkError<V::Error>> {
    let mut s = W::Struct::read_from_bytes(args).map_err(|_| size::<W, _>(args.len()))?;
    v.args::<W>(&mut s).map_err(WalkError::Visitor)?;
    args.copy_from_slice(s.as_bytes());
    Ok(())
}

fn walk_struct_and_payload<W: PayloadWalk, V: Visitor>(
    args: &mut [u8],
    v: &mut V,
) -> Result<(), WalkError<V::Error>> {
    let got = args.len();
    let (fields, payload) = args
        .split_at_mut_checked(size_of::<W::Struct>())
        .ok_or_else(|| size::<W, _>(got))?;
    let mut s = W::Struct::read_from_bytes(fields).map_err(|_| size::<W, _>(got))?;
    if let Err(rule) = W::check_payload(&s, payload) {
        v.deny(rule).map_err(WalkError::Visitor)?;
    }
    v.args::<W>(&mut s).map_err(WalkError::Visitor)?;
    W::walk_payload(payload, v).map_err(WalkError::Visitor)?;
    fields.copy_from_slice(s.as_bytes());
    Ok(())
}

fn size<W: Walk, E>(got: usize) -> WalkError<E> {
    WalkError::Size {
        struct_size: size_of::<W::Struct>(),
        got,
    }
}

#[cfg(test)]
mod tests;
