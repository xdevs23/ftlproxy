// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::ObjectFact;
use ftlproxy_wire::Errno;

/// Where the returned struct of a call takes each fact about the object that the call creates,
/// until the walk ends and the object has its home in the session.
#[derive(Default)]
pub(super) struct NewObjectFacts {
    mmap_offset: Option<usize>,
    size: Option<usize>,
}

impl NewObjectFacts {
    /// # Errors
    ///
    /// Fails with `EIO` when the walk already reported `fact` about the object.
    pub(super) fn defer(&mut self, fact: ObjectFact, at: usize) -> Result<(), Errno> {
        let slot = match fact {
            ObjectFact::MmapOffset => &mut self.mmap_offset,
            ObjectFact::Size => &mut self.size,
        };
        match slot.replace(at) {
            None => Ok(()),
            Some(_) => Err(Errno::EIO),
        }
    }

    pub(super) fn deferred(self) -> impl Iterator<Item = (ObjectFact, usize)> {
        let mmap_offset = self.mmap_offset.map(|at| (ObjectFact::MmapOffset, at));
        let size = self.size.map(|at| (ObjectFact::Size, at));
        mmap_offset.into_iter().chain(size)
    }
}
