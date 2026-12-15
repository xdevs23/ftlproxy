// SPDX-License-Identifier: GPL-3.0-only

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use super::FreeRanges;
use crate::setup::PAGE;

fn allocate(ranges: &mut FreeRanges, len: u64) -> Option<u64> {
    let offset = ranges.first_fit(len)?;
    ranges.take(offset, len);
    Some(offset)
}

fn allocate_aligned(ranges: &mut FreeRanges, len: u64, align: NonZeroU64) -> Option<u64> {
    let offset = ranges.first_fit_aligned(len, align)?;
    ranges.take(offset, len);
    Some(offset)
}

#[test]
fn ranges_are_allocated_first_fit_and_join_again_when_freed() {
    let mut ranges = FreeRanges::new(8 * PAGE.get());
    let taken: Vec<_> = [PAGE.get(), 2 * PAGE.get(), PAGE.get()]
        .map(|len| allocate(&mut ranges, len))
        .into();
    assert_eq!(taken, [Some(0), Some(PAGE.get()), Some(3 * PAGE.get())]);
    ranges.release(PAGE.get(), 2 * PAGE.get());
    assert_eq!(
        allocate(&mut ranges, 3 * PAGE.get()),
        Some(4 * PAGE.get()),
        "the gap has 2 pages"
    );
    assert_eq!(allocate(&mut ranges, PAGE.get()), Some(PAGE.get()));
    ranges.release(0, PAGE.get());
    ranges.release(3 * PAGE.get(), PAGE.get());
    ranges.release(PAGE.get(), PAGE.get());
    assert!(!ranges.all_free());
    ranges.release(4 * PAGE.get(), 3 * PAGE.get());
    assert!(ranges.all_free());
}

#[test]
fn aligned_allocation_splits_into_prefix_and_suffix_and_coalesces_on_release() {
    let align = NonZeroU64::new(4 * PAGE.get()).unwrap();
    let mut ranges = FreeRanges::new(12 * PAGE.get());
    assert_eq!(allocate(&mut ranges, PAGE.get()), Some(0));
    assert_eq!(
        allocate_aligned(&mut ranges, align.get(), align),
        Some(4 * PAGE.get())
    );
    assert_eq!(
        ranges.by_offset(),
        &BTreeMap::from([
            (PAGE.get(), 3 * PAGE.get()),
            (8 * PAGE.get(), 4 * PAGE.get()),
        ])
    );
    assert_eq!(allocate(&mut ranges, 2 * PAGE.get()), Some(PAGE.get()));
    assert_eq!(allocate(&mut ranges, PAGE.get()), Some(3 * PAGE.get()));
    assert_eq!(
        ranges.by_offset(),
        &BTreeMap::from([(8 * PAGE.get(), 4 * PAGE.get())])
    );
    ranges.release(4 * PAGE.get(), align.get());
    ranges.release(PAGE.get(), 2 * PAGE.get());
    ranges.release(3 * PAGE.get(), PAGE.get());
    assert!(!ranges.all_free());
    ranges.release(0, PAGE.get());
    assert!(ranges.all_free());
}

#[test]
fn aligned_fit_returns_none_on_no_fit_or_u64_overflow() {
    let align = NonZeroU64::new(4 * PAGE.get()).unwrap();
    let mut ranges = FreeRanges::new(6 * PAGE.get());
    assert_eq!(allocate(&mut ranges, PAGE.get()), Some(0));
    assert_eq!(ranges.first_fit_aligned(align.get(), align), None);
    assert_eq!(ranges.first_fit(align.get()), Some(PAGE.get()));

    let mut near_max = FreeRanges::new(u64::MAX);
    near_max.take(0, u64::MAX - PAGE.get() + 1);
    let double_page = NonZeroU64::new(2 * PAGE.get()).unwrap();
    assert_eq!(near_max.first_fit_aligned(PAGE.get(), double_page), None);

    let mut huge_len = FreeRanges::new(u64::MAX);
    huge_len.take(0, 1);
    assert_eq!(huge_len.first_fit_aligned(u64::MAX, PAGE), None);
}
