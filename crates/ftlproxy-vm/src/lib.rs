// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The binding records of a VM: what backs each range of its GPU addresses, as the bind
//! operations that a walk reports with [`ftlproxy_core::walk::Visitor::binds`] leave it.
//!
//! A map replaces the parts of earlier mappings that its range covers, an unmap removes them, and
//! an unmap of an object removes every range that maps it, as the driver does. The records are a
//! list of mappings sorted by address that the embedding provides through [`List`]: a kernel vector
//! in the module, a `Vec` in userspace. Each mapping has the object of its operation as a value of
//! the embedding, such as an id or a counted reference.
//!
//! An operation adds at most two mappings to the list: a map in the middle of an earlier mapping
//! splits it in two and adds itself. [`Bindings::reserve`] makes room for that ahead of a bind, so
//! that recording the operations after the bind succeeded allocates nothing.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(any(test, feature = "alloc"))]
extern crate alloc;

use core::ops::Range;

use ftlproxy_core::walk::{Backing, Binding};
use ftlproxy_wire::OutOfMemory;

/// One range of GPU addresses, `start` included and `end` not, and what backs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping<O> {
    /// The first address.
    pub start: u64,
    /// The address after the last one.
    pub end: u64,
    /// The object of the operation that mapped the range, if it had one.
    pub object: Option<O>,
    /// The address that the operation that mapped the range mapped to `backing`. Each address of
    /// the range maps to `backing` moved by its distance from this one, which a split leaves as
    /// it is.
    pub origin: u64,
    /// What backs `origin`.
    pub backing: Backing,
    /// Whether the GPU may write the range.
    pub writable: bool,
}

impl<O: Clone> Mapping<O> {
    fn until(&self, end: u64) -> Mapping<O> {
        Mapping {
            end,
            ..self.clone()
        }
    }

    fn from(&self, start: u64) -> Mapping<O> {
        Mapping {
            start,
            ..self.clone()
        }
    }
}

/// A place in an object: the object, and the offset in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectOffset<O> {
    /// The object.
    pub object: O,
    /// The offset in the object.
    pub offset: u64,
}

/// The mappings of a VM, sorted by address and without overlaps.
pub trait List {
    /// The object of a mapping.
    type Object: Clone + PartialEq;

    /// The mappings.
    fn mappings(&self) -> &[Mapping<Self::Object>];

    /// # Errors
    ///
    /// Fails without memory for the room.
    fn reserve(&mut self, additional: usize) -> Result<(), OutOfMemory>;

    /// # Errors
    ///
    /// Fails without memory for the mapping.
    fn insert(&mut self, index: usize, mapping: Mapping<Self::Object>) -> Result<(), OutOfMemory>;

    /// Removes every mapping for which `keep` is false, the others moving once.
    fn retain(&mut self, keep: impl FnMut(&Mapping<Self::Object>) -> bool);
}

/// The binding records of one VM.
#[derive(Clone, Debug, Default)]
pub struct Bindings<L> {
    list: L,
}

impl<L: List> Bindings<L> {
    /// The records of a VM without mappings, in `list`, which is empty.
    pub fn new(list: L) -> Bindings<L> {
        Bindings { list }
    }

    /// The mappings, by address.
    pub fn mappings(&self) -> &[Mapping<L::Object>] {
        self.list.mappings()
    }

    /// Where the `len` bytes from the GPU address `addr` on lie in an object, if one mapping of an
    /// object covers all of them.
    pub fn object_at(&self, addr: u64, len: usize) -> Option<ObjectOffset<L::Object>> {
        let end = addr.checked_add(u64::try_from(len).ok()?)?;
        let mappings = self.mappings();
        let mapping = mappings.get(mappings.partition_point(|m| m.end <= addr))?;
        let Backing::Object { offset } = mapping.backing else {
            return None;
        };
        if mapping.start > addr || end > mapping.end {
            return None;
        }
        Some(ObjectOffset {
            object: mapping.object.clone()?,
            offset: offset.checked_add(addr.checked_sub(mapping.origin)?)?,
        })
    }

    /// # Errors
    ///
    /// Fails without memory for the room.
    pub fn reserve(&mut self, operations: usize) -> Result<(), OutOfMemory> {
        self.list
            .reserve(operations.checked_mul(2).ok_or(OutOfMemory)?)
    }

    /// # Errors
    ///
    /// Fails without room for the operation, after [`Bindings::reserve`] made none.
    pub fn apply(
        &mut self,
        object: Option<L::Object>,
        binding: Binding,
    ) -> Result<(), OutOfMemory> {
        match binding {
            Binding::Map {
                addr,
                range,
                backing,
                writable,
            } => {
                let end = addr.saturating_add(range);
                if end == addr {
                    return Ok(());
                }
                let index = self.clear(addr, end)?;
                let mapping = Mapping {
                    start: addr,
                    end,
                    object,
                    origin: addr,
                    backing,
                    writable,
                };
                self.list.insert(index, mapping)
            }
            Binding::Unmap { addr, range } => {
                self.clear(addr, addr.saturating_add(range)).map(drop)
            }
            Binding::UnmapAll => {
                self.list.retain(|m| m.object != object);
                Ok(())
            }
            Binding::Keep => Ok(()),
        }
    }

    fn clear(&mut self, start: u64, end: u64) -> Result<usize, OutOfMemory> {
        let mappings = self.mappings();
        let covered = Range {
            start: mappings.partition_point(|m| m.end <= start),
            end: mappings.partition_point(|m| m.start < end),
        };
        let head = (mappings.get(covered.start)).filter(|m| m.start < start);
        let head = head.map(|m| m.until(start));
        let tail = covered
            .end
            .checked_sub(1)
            .and_then(|last| mappings.get(last));
        let tail = tail.filter(|m| m.end > end).map(|m| m.from(end));
        if !covered.is_empty() {
            let mut index = 0;
            self.list.retain(|_| {
                let keep = !covered.contains(&index);
                index += 1;
                keep
            });
        }
        let mut index = covered.start;
        if let Some(head) = head {
            self.list.insert(index, head)?;
            index += 1;
        }
        if let Some(tail) = tail {
            self.list.insert(index, tail)?;
        }
        Ok(index)
    }
}

#[cfg(any(test, feature = "alloc"))]
impl<O: Clone + PartialEq> List for alloc::vec::Vec<Mapping<O>> {
    type Object = O;

    fn mappings(&self) -> &[Mapping<O>] {
        self
    }

    fn reserve(&mut self, additional: usize) -> Result<(), OutOfMemory> {
        self.try_reserve_exact(additional).map_err(|_| OutOfMemory)
    }

    fn insert(&mut self, index: usize, mapping: Mapping<O>) -> Result<(), OutOfMemory> {
        if self.len() == self.capacity() {
            return Err(OutOfMemory);
        }
        alloc::vec::Vec::insert(self, index, mapping);
        Ok(())
    }

    fn retain(&mut self, keep: impl FnMut(&Mapping<O>) -> bool) {
        alloc::vec::Vec::retain(self, keep);
    }
}

#[cfg(test)]
mod tests;
