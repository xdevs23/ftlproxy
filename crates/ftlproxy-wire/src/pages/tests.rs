// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec;
use alloc::vec::Vec;

use crate::pages::{self, Entries, PageRun};

#[test]
fn page_entries_come_back_in_order_with_their_runs() {
    let runs = [
        PageRun {
            addr: 0x10_0000,
            len: 0x4000,
        },
        PageRun {
            addr: 0x80_0000,
            len: 0x1000,
        },
    ];
    let mut list = vec![0xff];
    pages::push(&mut list, &runs).unwrap();
    pages::push(&mut list, &[]).unwrap();
    let entries: Vec<Vec<PageRun>> = Entries::new(&mut list[1..])
        .map(|entry| entry.unwrap().collect())
        .collect();
    assert_eq!(entries, [runs.to_vec(), Vec::new()]);
    let cut = list.len() - 1;
    assert!(Entries::new(&mut list[1..cut]).any(|entry| entry.is_err()));
}
