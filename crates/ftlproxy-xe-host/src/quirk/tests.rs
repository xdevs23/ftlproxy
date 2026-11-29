// SPDX-License-Identifier: GPL-3.0-only

use super::{GraphicsVersion, Platform, QUIRKS, Quirk, platform_in};

fn version(major: u16) -> GraphicsVersion {
    GraphicsVersion { major }
}

fn quirk(graphics_major: core::ops::RangeInclusive<u16>, coherent_pat: u16) -> Quirk {
    Quirk {
        graphics_major,
        platform: Platform {
            coherent_pat,
            mem_copy: None,
        },
    }
}

fn coherent_pat_in(quirks: &[&Quirk], major: u16) -> Option<u16> {
    platform_in(quirks, version(major)).map(|platform| platform.coherent_pat)
}

fn first_overlap(quirks: &[&Quirk]) -> Option<(usize, usize)> {
    quirks.iter().enumerate().find_map(|(index, first)| {
        let (first_start, first_end) = first.graphics_major.clone().into_inner();
        quirks[index + 1..]
            .iter()
            .position(|second| {
                let (start, end) = second.graphics_major.clone().into_inner();
                start <= first_end && first_start <= end
            })
            .map(|offset| (index, index + 1 + offset))
    })
}

#[test]
fn platform_is_found_for_each_version_of_an_entry_from_its_first_to_its_last() {
    let (low, high) = (quirk(20..=22, 1), quirk(30..=30, 2));
    let table = [&low, &high];
    for (major, pat) in [(20, 1), (21, 1), (22, 1), (30, 2)] {
        assert_eq!(coherent_pat_in(&table, major), Some(pat), "version {major}");
    }
}

#[test]
fn platform_is_missing_for_a_version_that_no_entry_covers() {
    let (low, high) = (quirk(20..=22, 1), quirk(30..=30, 2));
    let table = [&low, &high];
    for major in [0, 19, 23, 29, 31, u16::MAX] {
        assert_eq!(coherent_pat_in(&table, major), None, "version {major}");
    }
}

#[test]
fn the_first_entry_that_covers_a_version_wins() {
    let (first, second) = (quirk(20..=30, 1), quirk(25..=35, 2));
    assert_eq!(coherent_pat_in(&[&first, &second], 25), Some(1));
    assert_eq!(coherent_pat_in(&[&second, &first], 25), Some(2));
    assert_eq!(coherent_pat_in(&[&first, &second], 31), Some(2));
}

#[test]
fn entries_of_the_table_cover_versions_and_no_version_twice() {
    for quirk in QUIRKS {
        assert!(
            !quirk.graphics_major.is_empty(),
            "{:?}",
            quirk.graphics_major
        );
    }
    assert_eq!(first_overlap(QUIRKS), None);
}

#[test]
fn overlap_is_found_for_entries_that_share_a_version() {
    let low = quirk(20..=30, 0);
    let shares_30 = quirk(30..=35, 0);
    let above = quirk(36..=40, 0);
    assert_eq!(first_overlap(&[&low, &above, &shares_30]), Some((0, 2)));
    assert_eq!(first_overlap(&[&low, &above]), None);
}
