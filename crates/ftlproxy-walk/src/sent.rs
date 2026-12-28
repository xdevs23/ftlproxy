// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The walk of a call as the caller sent it. The segments of the call contain the bytes behind
//! each pointer whose bytes the callee reads, one segment per pointer in the order of the walk,
//! and a visitor of the sent call passes over them one after the other. The functions here are
//! the bodies of the methods of [`Visitor`] for the pointer fields of such a visitor.

use ftlproxy_core::walk::{Dir, RecordList, SubmittedWork, Visitor, Walk};

use crate::{walk_each, walk_each_record};

/// A visitor of a call as the caller sent it, which finds the bytes behind each pointer whose
/// bytes the callee reads in the next segment of the call.
pub trait SentSegments<'a>: Visitor {
    /// # Errors
    ///
    /// Fails with the error that the visitor returns when the call does not have a segment left.
    fn next_segment(&mut self) -> Result<&'a mut [u8], Self::Error>;

    /// The error that the visitor returns for a segment that is not a whole number of the structs
    /// of its array.
    fn not_structs() -> Self::Error;
}

/// # Errors
///
/// Fails with the error of `v` when the call does not have a segment left.
pub fn blob<'a, V: SentSegments<'a>>(v: &mut V, len: u32, dir: Dir) -> Result<(), V::Error> {
    if len != 0 && dir.sends() {
        let _bytes = v.next_segment()?;
    }
    Ok(())
}

/// # Errors
///
/// Fails with the error of `v` when the call does not have a segment left, when the segment is
/// not a whole number of structs, or when `v` stops the walk of a struct.
pub fn array<'a, W: Walk, V: SentSegments<'a>>(
    v: &mut V,
    count: u32,
    dir: Dir,
) -> Result<(), V::Error> {
    if count != 0 && dir.sends() {
        let structs = v.next_segment()?;
        walk_each::<W, V>(structs, v).map_err(|error| error.or_size(V::not_structs()))?;
    }
    Ok(())
}

/// # Errors
///
/// Fails with the error of `v` when the call does not have a segment left, when the segment is
/// not a whole number of structs, or when `v` stops the walk of a struct.
pub fn pointers<'a, W: Walk, V: SentSegments<'a>>(v: &mut V, count: u32) -> Result<(), V::Error> {
    array::<W, V>(v, count, Dir::In)
}

/// # Errors
///
/// Fails with the error of `v` when the call does not have a segment left.
pub fn chain<'a, V: SentSegments<'a>>(v: &mut V) -> Result<(), V::Error> {
    v.next_segment().map(drop)
}

/// # Errors
///
/// Fails with the error of `v` when the call does not have a segment left.
pub fn syncs<'a, V: SentSegments<'a>>(
    v: &mut V,
    count: u32,
) -> Result<Option<&'a mut [u8]>, V::Error> {
    if count == 0 {
        return Ok(None);
    }
    v.next_segment().map(Some)
}

/// # Errors
///
/// Fails with the error of `v` when the call does not have a segment left, when the segment is
/// not a whole number of records, or when `v` stops the walk of a record.
pub fn record_list<'a, R: RecordList, V: SentSegments<'a>>(
    v: &mut V,
    count: u32,
    work: SubmittedWork,
) -> Result<(), V::Error> {
    if count != 0 {
        let records = v.next_segment()?;
        walk_each_record::<R, V>(records, v, work)
            .map_err(|error| error.or_size(V::not_structs()))?;
    }
    Ok(())
}
