// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The helpers that the workers use with the walks of ioctl argument structs.
//!
//! The traits [`Walk`], [`Visitor`], [`ftlproxy_core::walk::Ioctl`] and
//! [`ftlproxy_core::walk::Registry`] are in the module [`ftlproxy_core::walk`], and code that uses
//! them imports them from there. This crate contains the helpers that the workers add to them:
//!
//! * [`sent`]: the bodies of the pointer methods of a visitor that walks a call exactly as the
//!   caller sent it.
//! * [`walk_each`]: the walk of the structs of a byte array, one after the other.
//! * [`Reported`]: the sum of the lengths that a callee reports.
//! * [`Counterpart`]: the bytes of another copy of a walked struct.
//! * [`restore_sent_fields`]: the fields of the caller in an array that a callee returns.
//!
//! This crate does not refer to a driver.

#![no_std]
#![forbid(unsafe_code)]

use core::ops::Range;
use core::slice::ChunksExactMut;

use ftlproxy_core::walk::{
    Field, Fit, PartialVisitor, RecordList, Report, Rule, SubmittedWork, Visitor, Walk, WalkError,
};
use zerocopy::{FromBytes, IntoBytes};

pub use restore::{RestoreError, restore_sent_fields};

mod restore;
pub mod sent;

/// # Errors
///
/// Fails with [`WalkError::Size`] for bytes that are not a whole number of structs, and with
/// [`WalkError::Visitor`] for an error that the visitor returns.
pub fn walk_each<W: Walk, V: Visitor>(
    bytes: &mut [u8],
    v: &mut V,
) -> Result<(), WalkError<V::Error>> {
    let not_structs = not_whole::<W::Struct, _>(bytes);
    for bytes in whole_structs::<W::Struct, _>(bytes)? {
        let mut s = W::Struct::read_from_bytes(bytes).map_err(|_| not_structs())?;
        v.inline::<W>(&mut s).map_err(WalkError::Visitor)?;
        s.write_to(bytes).map_err(|_| not_structs())?;
    }
    Ok(())
}

/// Walks the records of a [`RecordList`] stored one after the other in `bytes`.
///
/// # Errors
///
/// Fails with [`WalkError::Size`] for bytes that are not a whole number of records, and with
/// [`WalkError::Visitor`] for an error that the visitor returns.
pub fn walk_each_record<R: RecordList, V: Visitor>(
    bytes: &mut [u8],
    v: &mut V,
    work: SubmittedWork,
) -> Result<(), WalkError<V::Error>> {
    let not_records = not_whole::<R::Record, _>(bytes);
    for bytes in whole_structs::<R::Record, _>(bytes)? {
        let mut record = R::Record::read_from_bytes(bytes).map_err(|_| not_records())?;
        R::walk_record(&mut record, v, work).map_err(WalkError::Visitor)?;
        record.write_to(bytes).map_err(|_| not_records())?;
    }
    Ok(())
}

/// The structs `T` stored one after the other in `bytes`.
fn whole_structs<T, E>(bytes: &mut [u8]) -> Result<ChunksExactMut<'_, u8>, WalkError<E>> {
    if bytes.len().checked_rem(size_of::<T>()) != Some(0) {
        return Err(not_whole::<T, E>(bytes)());
    }
    Ok(bytes.chunks_exact_mut(size_of::<T>()))
}

/// The error for `bytes` that are not a whole number of structs `T`.
fn not_whole<T, E>(bytes: &[u8]) -> impl Fn() -> WalkError<E> + use<T, E> {
    let (struct_size, got) = (size_of::<T>(), bytes.len());
    move || WalkError::Size { struct_size, got }
}

/// The lengths of the fields of kind [`Visitor::reported_out`] in a struct.
///
/// A call that claims lengths has to be checked against the lengths the callee reports before
/// anything is allocated for it: [`Reported::ask`] turns a copy of the call into the call that
/// asks for the lengths, and [`Reported::read`] reads them from the struct that call returns.
/// The lengths of each fit add up, which every walk of the uAPI has at most one of.
pub struct Reported {
    exact: u64,
    at_most: u64,
    ask: bool,
}

impl Reported {
    /// A visitor that adds up the lengths of the walked struct.
    #[must_use]
    pub fn read() -> Reported {
        Reported {
            exact: 0,
            at_most: 0,
            ask: false,
        }
    }

    /// A visitor that adds up the lengths of the walked struct and sets each of them to 0.
    #[must_use]
    pub fn ask() -> Reported {
        Reported {
            ask: true,
            ..Reported::read()
        }
    }

    /// Whether the walked struct claims any length.
    #[must_use]
    pub fn claims(&self) -> bool {
        self.exact != 0 || self.at_most != 0
    }

    /// Whether a callee that reported the lengths of this visitor accepts the lengths `claimed`.
    #[must_use]
    pub fn admits(&self, claimed: &Reported) -> bool {
        claimed.exact == self.exact && claimed.at_most <= self.at_most
    }
}

impl PartialVisitor for Reported {
    type Error = &'static dyn Rule;

    fn reported_out(
        &mut self,
        _: &mut u64,
        len: &mut u32,
        report: Report,
    ) -> Result<(), &'static dyn Rule> {
        let sum = match report.fit {
            Fit::Exact => &mut self.exact,
            Fit::AtMost => &mut self.at_most,
        };
        *sum = sum
            .checked_add(u64::from(*len))
            .ok_or(&LengthsOverflow as &'static dyn Rule)?;
        if self.ask {
            *len = 0;
        }
        Ok(())
    }

    fn deny(&mut self, rule: &'static dyn Rule) -> Result<(), &'static dyn Rule> {
        Err(rule)
    }
}

/// The lengths that a call reports add up to more than 64 bits, which [`Reported`] cannot count.
#[derive(Debug)]
pub struct LengthsOverflow;

impl Rule for LengthsOverflow {}

/// The bytes of another copy of a walked struct, into which a visitor copies fields of the walked
/// struct, each to its own offset.
///
/// A visitor that walks one copy of a struct and builds its result in another, such as the struct
/// a call returned, places the counterpart at the walked struct in [`Visitor::args`] and then
/// copies the fields it hands out.
pub struct Counterpart<'a> {
    bytes: &'a mut [u8],
    start: usize,
    held: Option<Range<usize>>,
}

impl<'a> Counterpart<'a> {
    /// The counterpart `bytes`, to be placed with [`Counterpart::place`].
    pub fn new(bytes: &'a mut [u8]) -> Counterpart<'a> {
        Counterpart {
            bytes,
            start: 0,
            held: None,
        }
    }

    /// Takes `s` as the walked struct whose fields [`Counterpart::copy`] receives.
    pub fn place<S>(&mut self, s: &S) {
        self.start = core::ptr::from_ref(s).addr();
    }

    /// Holds the byte span of `field` in the counterpart so later [`Counterpart::copy`] calls skip
    /// writing those bytes. Fails if `field` lies outside the counterpart or a span is already
    /// held.
    pub fn hold<T: Field>(&mut self, field: &T) -> Option<()> {
        if self.held.is_some() {
            return None;
        }
        let offset = self.offset(field)?;
        let end = offset.checked_add(size_of::<T>())?;
        if end > self.bytes.len() {
            return None;
        }
        self.held = Some(offset..end);
        Some(())
    }

    /// Copies `field`, a field of the walked struct, to its offset in the counterpart, skipping
    /// bytes held by [`Counterpart::hold`]. Fails if the field lies outside the counterpart.
    pub fn copy<T: Field>(&mut self, field: &T) -> Option<()> {
        let offset = self.offset(field)?;
        let Some(held) = self.held.as_ref() else {
            return self.set(offset, field);
        };
        let src = field.as_bytes();
        let end = offset.checked_add(src.len())?;
        let dst = self.bytes.get_mut(offset..end)?;
        if offset < held.start {
            let prefix = end.min(held.start) - offset;
            dst[..prefix].copy_from_slice(&src[..prefix]);
        }
        if end > held.end {
            let suffix = offset.max(held.end) - offset;
            dst[suffix..].copy_from_slice(&src[suffix..]);
        }
        Some(())
    }

    /// The value at the offset of `field`, a field of the walked struct, in the counterpart. Fails
    /// if the field lies outside the counterpart.
    pub fn get<T: Field>(&self, field: &T) -> Option<T> {
        let offset = self.offset(field)?;
        let (value, _) = T::read_from_prefix(self.bytes.get(offset..)?).ok()?;
        Some(value)
    }

    /// The offset of `field`, a field of the walked struct, in the struct.
    pub fn offset<T: Field>(&self, field: &T) -> Option<usize> {
        core::ptr::from_ref(field).addr().checked_sub(self.start)
    }

    /// Writes `value` at `offset` in the counterpart. Fails if it lies outside.
    pub fn set<T: Field>(&mut self, offset: usize, value: &T) -> Option<()> {
        let target = self.bytes.get_mut(offset..)?.get_mut(..size_of::<T>())?;
        target.copy_from_slice(value.as_bytes());
        Some(())
    }

    /// The counterpart, with the copied fields.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.bytes
    }
}

#[cfg(test)]
mod tests;
