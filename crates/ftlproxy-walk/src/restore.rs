// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The fields of the caller in an array that a callee returns.
//!
//! A worker that sends an array to a callee changes each field that names something into its own
//! name of that thing, and the callee returns the array with those names. A callee may also write
//! into a field that the caller sets to zero. [`restore_sent_fields`] puts the names of the caller
//! and those zeros back into the returned array, so that the caller reads its own values, as it
//! does in a field of the argument struct.

use ftlproxy_core::walk::{
    Dir, Field, Link, Name, RecordList, Rule, SignalSyncs, SubmittedWork, SyncArray, SyncUse,
    Visitor, WaitSyncs, Walk, WalkError,
};
use zerocopy::{FromBytes, IntoBytes};

use crate::{not_whole, whole_structs};

/// Why [`restore_sent_fields`] stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreError {
    /// A field names a new thing, whose name only the callee gives.
    NamesNewThing,
    /// The caller has no value for a named field.
    OriginalMissing,
    /// The walk of a returned struct hands a field that lies outside the struct.
    FieldOutside,
    /// The walk of a returned struct denies it.
    Denied,
}

/// Sets each field that a struct of `W` in `returned` names an existing thing with to `original`
/// of its offset in `returned`, the value that the caller had there, restores each pointer field
/// so callee heap addresses do not leak back, and sets each field that the caller sets to zero to
/// zero.
///
/// # Errors
///
/// Fails with [`WalkError::Size`] for bytes that are not a whole number of structs, and with
/// [`WalkError::Visitor`] for a field that names a new thing, a field that `original` has no value
/// for, a field outside its struct and a struct that its walk denies.
pub fn restore_sent_fields<W: Walk>(
    returned: &mut [u8],
    mut original: impl FnMut(usize) -> Option<u32>,
) -> Result<(), WalkError<RestoreError>> {
    let not_structs = not_whole::<W::Struct, _>(returned);
    let size = size_of::<W::Struct>();
    for (index, bytes) in whole_structs::<W::Struct, _>(returned)?.enumerate() {
        let mut walked = W::Struct::read_from_bytes(bytes).map_err(|_| not_structs())?;
        let mut sent = SentFields {
            walked_at: core::ptr::from_ref(&walked).addr(),
            offset: index * size,
            returned: bytes,
            original: &mut original,
        };
        W::walk(&mut walked, &mut sent).map_err(WalkError::Visitor)?;
    }
    Ok(())
}

/// The visitor of [`restore_sent_fields`] for a copy at the address `walked_at` of the struct
/// `returned`, which is at `offset` in the returned array.
struct SentFields<'s, O> {
    walked_at: usize,
    offset: usize,
    returned: &'s mut [u8],
    original: &'s mut O,
}

/// The bytes of `returned` where a copy of it at the address `walked_at` has `field`, and their
/// offset in the struct.
fn returned_field<'r, T: Field>(
    returned: &'r mut [u8],
    walked_at: usize,
    field: &T,
) -> Result<(usize, &'r mut [u8]), RestoreError> {
    let start = (core::ptr::from_ref(field).addr())
        .checked_sub(walked_at)
        .ok_or(RestoreError::FieldOutside)?;
    let end = start
        .checked_add(size_of::<T>())
        .ok_or(RestoreError::FieldOutside)?;
    let bytes = (returned.get_mut(start..end)).ok_or(RestoreError::FieldOutside)?;
    Ok((start, bytes))
}

impl<O: FnMut(usize) -> Option<u32>> SentFields<'_, O> {
    fn restore_u32(&mut self, field: &mut u32) -> Result<(), RestoreError> {
        let offset = self.offset;
        let SentFields {
            walked_at,
            returned,
            original,
            ..
        } = self;
        let (in_struct, bytes) = returned_field(returned, *walked_at, field)?;
        let value = original(offset + in_struct).ok_or(RestoreError::OriginalMissing)?;
        bytes.copy_from_slice(value.as_bytes());
        Ok(())
    }

    fn restore_ptr(&mut self, ptr: &mut u64) -> Result<(), RestoreError> {
        let offset = self.offset;
        let SentFields {
            walked_at,
            returned,
            original,
            ..
        } = self;
        let (in_struct, bytes) = returned_field(returned, *walked_at, ptr)?;
        let low = original(offset + in_struct).ok_or(RestoreError::OriginalMissing)?;
        let high_offset = (offset + in_struct)
            .checked_add(size_of::<u32>())
            .ok_or(RestoreError::FieldOutside)?;
        let high = original(high_offset).ok_or(RestoreError::OriginalMissing)?;
        bytes[..4].copy_from_slice(low.as_bytes());
        bytes[4..].copy_from_slice(high.as_bytes());
        Ok(())
    }
}

impl<O: FnMut(usize) -> Option<u32>> Visitor for SentFields<'_, O> {
    type Error = RestoreError;

    fn scalar<T: Field>(&mut self, _: &mut T) -> Result<(), RestoreError> {
        Ok(())
    }

    fn must_be_zero<T: Field>(&mut self, field: &T) -> Result<(), RestoreError> {
        returned_field(self.returned, self.walked_at, field)?
            .1
            .fill(0);
        Ok(())
    }

    fn reserved<T: Field>(&mut self, field: &T) -> Result<(), RestoreError> {
        returned_field(self.returned, self.walked_at, field)?
            .1
            .fill(0);
        Ok(())
    }

    fn blob(&mut self, ptr: &mut u64, _: u32, _: Dir) -> Result<(), RestoreError> {
        self.restore_ptr(ptr)
    }

    fn optional_blob(&mut self, ptr: &mut u64, _: u32, _: Dir) -> Result<(), RestoreError> {
        self.restore_ptr(ptr)
    }

    fn array<W: Walk>(&mut self, ptr: &mut u64, _: u32, _: Dir) -> Result<(), RestoreError> {
        self.restore_ptr(ptr)
    }

    fn pointers<W: Walk>(&mut self, ptr: &mut u64, _: u32) -> Result<(), RestoreError> {
        self.restore_ptr(ptr)
    }

    fn chain<L: Link>(&mut self, ptr: &mut u64) -> Result<(), RestoreError> {
        self.restore_ptr(ptr)
    }

    fn syncs<S: WaitSyncs + SignalSyncs>(
        &mut self,
        entries: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), RestoreError> {
        self.restore_ptr(entries.ptr)
    }

    fn split_syncs<W: WaitSyncs, S: SignalSyncs>(
        &mut self,
        waits: SyncArray<'_>,
        signals: SyncArray<'_>,
        _: SubmittedWork,
    ) -> Result<(), RestoreError> {
        self.restore_ptr(waits.ptr)?;
        self.restore_ptr(signals.ptr)
    }

    fn record_list<R: RecordList>(
        &mut self,
        ptr: &mut u64,
        _: &mut u32,
        _: SubmittedWork,
    ) -> Result<(), RestoreError> {
        self.restore_ptr(ptr)
    }

    fn syncobj(
        &mut self,
        handle: &mut u32,
        _: Option<&mut u64>,
        _: SyncUse,
    ) -> Result<(), RestoreError> {
        self.restore_u32(handle)
    }

    fn names(&mut self, field: &mut u32, name: Name) -> Result<(), RestoreError> {
        if matches!(name, Name::Gpu { .. }) {
            return Ok(());
        }
        if matches!(
            name,
            Name::NewObject { .. } | Name::NewVm { .. } | Name::NewQueue { .. }
        ) {
            return Err(RestoreError::NamesNewThing);
        }
        self.restore_u32(field)
    }

    fn deny(&mut self, _: &'static dyn Rule) -> Result<(), RestoreError> {
        Err(RestoreError::Denied)
    }
}

#[cfg(test)]
mod tests;
