// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::num::{NonZeroU32, NonZeroU64};

#[cfg(doc)]
use super::Visitor;

/// What one operation of a bind does to the GPU addresses of its VM. Addresses and lengths are in
/// bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    /// Maps the `range` bytes from `addr` on to `backing`, in place of the parts of earlier
    /// mappings that the range covers.
    Map {
        /// The first address.
        addr: u64,
        /// The length.
        range: u64,
        /// What the range maps to.
        backing: Backing,
        /// Whether the GPU may write the range, which a read-only map forbids.
        writable: bool,
    },
    /// Unmaps the `range` bytes from `addr` on.
    Unmap {
        /// The first address.
        addr: u64,
        /// The length.
        range: u64,
    },
    /// Unmaps every range that maps the object of the operation.
    UnmapAll,
    /// Changes no mapping, as a prefetch does.
    Keep,
}

/// What a mapped range of GPU addresses maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backing {
    /// The object of the operation, from `offset` on.
    Object {
        /// The offset in the object of the first address.
        offset: u64,
    },
    /// The memory of the caller from the address `addr` on.
    Memory {
        /// The address of the caller of the first address.
        addr: u64,
    },
    /// Nothing: reads return zeros and writes go nowhere.
    Null,
}

/// Memory of the caller that an operation of a bind maps, as the call gives it: `len` bytes from
/// `addr` on, which the GPU may write if `writable`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerSpan {
    /// The address of the first byte.
    pub addr: u64,
    /// The number of bytes.
    pub len: u64,
    /// Whether the GPU may write the memory.
    pub writable: bool,
}

impl CallerSpan {
    /// The memory in pages of `page_size` bytes: `None` unless the address and the length are
    /// whole pages, and the length is not 0.
    #[must_use]
    pub fn in_pages_of(self, page_size: NonZeroU64) -> Option<CallerMemory> {
        CallerMemory::new(self.addr, self.len, page_size, self.writable)
    }
}

/// Memory of the caller that an operation of a bind maps: a whole number of pages, at least one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallerMemory {
    addr: u64,
    pages: NonZeroU64,
    page_size: NonZeroU64,
    writable: bool,
}

impl CallerMemory {
    /// The `len` bytes of the caller at `addr`, which the GPU may write if `writable`, in pages of
    /// `page_size` bytes: `None` unless the address and the length are whole pages, and the length
    /// is not 0.
    #[must_use]
    pub fn new(addr: u64, len: u64, page_size: NonZeroU64, writable: bool) -> Option<CallerMemory> {
        let page = page_size.get();
        if !addr.is_multiple_of(page) || !len.is_multiple_of(page) {
            return None;
        }
        Some(CallerMemory {
            addr,
            pages: NonZeroU64::new(len / page)?,
            page_size,
            writable,
        })
    }

    /// The address of the first byte.
    #[must_use]
    pub fn addr(&self) -> u64 {
        self.addr
    }

    /// The number of pages.
    #[must_use]
    pub fn pages(&self) -> NonZeroU64 {
        self.pages
    }

    /// The bytes of a page.
    #[must_use]
    pub fn page_size(&self) -> NonZeroU64 {
        self.page_size
    }

    /// The number of bytes, which fit a `u64` since [`CallerMemory::new`] took them as one.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.pages.get() * self.page_size.get()
    }

    /// Whether the GPU may write the memory.
    #[must_use]
    pub fn writable(&self) -> bool {
        self.writable
    }
}

/// Where memory of the caller lies in an object that a visitor has for it: the id of the object
/// with the visitor, and the offset in the object of the first byte of the memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryObject {
    /// The id of the object.
    pub object: NonZeroU32,
    /// The offset of the memory in the object.
    pub offset: u64,
}

/// The object of an operation of a bind, as [`Visitor::binds`] gets it.
#[derive(Debug, PartialEq, Eq)]
pub enum BoundObject<'s> {
    /// The field of the operation with the handle of the object of the caller, 0 for none.
    Handle(&'s mut u32),
    /// The object that the visitor returned from [`Visitor::memory_object`], whose id the walk
    /// wrote into that field.
    Memory(NonZeroU32),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages_of(size: u64) -> NonZeroU64 {
        NonZeroU64::new(size).unwrap()
    }

    #[test]
    fn memory_of_whole_pages_counts_its_pages() {
        let memory = CallerMemory::new(0x2000, 0x3000, pages_of(0x1000), true).unwrap();
        assert_eq!(
            (memory.addr(), memory.pages().get(), memory.size()),
            (0x2000, 3, 0x3000)
        );
        assert!(memory.writable());
    }

    #[test]
    fn an_address_or_a_length_that_is_no_whole_page_is_refused() {
        for (addr, len) in [(0x2800, 0x1000), (0x2000, 0x1800), (0x2000, 0)] {
            assert_eq!(CallerMemory::new(addr, len, pages_of(0x1000), false), None);
        }
    }

    #[test]
    fn the_alignment_is_that_of_the_page_size_given() {
        let large = pages_of(0x10000);
        assert!(CallerMemory::new(0x1000, 0x1000, pages_of(0x1000), false).is_some());
        assert_eq!(CallerMemory::new(0x1000, 0x1000, large, false), None);
        assert_eq!(
            CallerMemory::new(0x10000, 0x20000, large, false).map(|memory| memory.pages().get()),
            Some(2)
        );
    }
}
