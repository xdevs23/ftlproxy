// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::num::NonZeroU64;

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

    pub(crate) fn first_fit_aligned(&self, len: u64, align: NonZeroU64) -> Option<u64> {
        self.by_offset.iter().find_map(|(&start, &free)| {
            let aligned = start.checked_next_multiple_of(align.get())?;
            let needed = (aligned - start).checked_add(len)?;
            (needed <= free).then_some(aligned)
        })
    }

    pub(crate) fn take(&mut self, offset: u64, len: u64) {
        let (&start, &free) = self
            .by_offset
            .range(..=offset)
            .next_back()
            .expect("a taken range lies within a free range");
        let end = offset
            .checked_add(len)
            .expect("a taken range ends within u64");
        let range_end = start
            .checked_add(free)
            .expect("a free range ends within u64");
        assert!(
            end <= range_end,
            "a taken range fits inside the free range that contains its start"
        );
        let removed = self.by_offset.remove(&start);
        assert_eq!(removed, Some(free));
        if offset > start {
            let previous = self.by_offset.insert(start, offset - start);
            assert!(previous.is_none());
        }
        if end < range_end {
            let previous = self.by_offset.insert(end, range_end - end);
            assert!(previous.is_none());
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
