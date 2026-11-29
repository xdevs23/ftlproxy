// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;

pub(crate) struct FreeRanges {
    size: u64,
    by_offset: BTreeMap<u64, u64>,
}

impl FreeRanges {
    pub(crate) fn new(size: u64) -> FreeRanges {
        FreeRanges {
            size,
            by_offset: BTreeMap::from([(0, size)]),
        }
    }

    pub(crate) fn all_free(&self) -> bool {
        self.by_offset.get(&0) == Some(&self.size)
    }

    pub(crate) fn first_fit(&self, len: u64) -> Option<u64> {
        let mut ranges = self.by_offset.iter();
        let (&offset, _) = ranges.find(|(_, free)| **free >= len)?;
        Some(offset)
    }

    pub(crate) fn take(&mut self, offset: u64, len: u64) {
        let free = self.by_offset.remove(&offset).filter(|&free| free >= len);
        let free = free.expect("a range is taken from the start of a free range that fits it");
        if free > len {
            let _no_free_range_starts_within_one = self.by_offset.insert(offset + len, free - len);
        }
    }

    pub(crate) fn release(&mut self, mut offset: u64, mut len: u64) {
        if let Some((&before, &before_len)) = self.by_offset.range(..offset).next_back()
            && before + before_len == offset
        {
            let _joined_below = self.by_offset.remove(&before);
            (offset, len) = (before, before_len + len);
        }
        if let Some(after_len) = self.by_offset.remove(&(offset + len)) {
            len += after_len;
        }
        let _no_free_range_starts_within_one = self.by_offset.insert(offset, len);
    }

    #[cfg(test)]
    pub(crate) fn by_offset(&self) -> &BTreeMap<u64, u64> {
        &self.by_offset
    }
}

#[cfg(test)]
mod tests;
