// SPDX-License-Identifier: GPL-3.0-only

use super::FreeRanges;
use crate::setup::PAGE;

fn allocate(ranges: &mut FreeRanges, len: u64) -> Option<u64> {
    let offset = ranges.first_fit(len)?;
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
