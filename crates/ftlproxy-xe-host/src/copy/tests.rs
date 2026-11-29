// SPDX-License-Identifier: GPL-3.0-only

use super::batch::Batch;
use crate::commands::{MEM_COPY, MEM_COPY_PAGE_MODE, MI_BATCH_BUFFER_END, MI_NOOP};
use crate::quirk::{self, GraphicsVersion};

fn xe2_batch() -> Batch {
    let version = GraphicsVersion { major: 20 };
    Batch::new(quirk::platform(version).unwrap().mem_copy.unwrap())
}

fn copies(batch: Batch) -> Vec<(u32, [u32; 3], u64, u64)> {
    let dwords = batch.end().unwrap();
    let (commands, end) = dwords.split_at(dwords.len() - dwords.len() % 10);
    assert!(
        matches!(end, [MI_BATCH_BUFFER_END] | [MI_BATCH_BUFFER_END, MI_NOOP]),
        "{end:x?}"
    );
    let (commands, []) = commands.as_chunks::<10>() else {
        unreachable!("whole commands")
    };
    commands
        .iter()
        .map(|command| {
            let address = |low: u32, high: u32| u64::from(low) | u64::from(high) << 32;
            (
                command[0],
                [command[1], command[2], command[3]],
                address(command[5], command[6]),
                address(command[7], command[8]),
            )
        })
        .collect()
}

#[test]
fn a_copy_takes_pages_between_the_bytes_before_and_after_them() {
    let mut batch = xe2_batch();
    batch.copy(0x1_0003, 0x2_0003, 600).unwrap();
    let pages = MEM_COPY | MEM_COPY_PAGE_MODE;
    assert_eq!(
        copies(batch),
        [
            (MEM_COPY, [252, 252, 0], 0x1_0003, 0x2_0003),
            (pages, [0, 0, 255], 0x1_0100, 0x2_0100),
            (MEM_COPY, [90, 90, 0], 0x1_0200, 0x2_0200),
        ]
    );
}

#[test]
fn a_copy_splits_where_the_widths_of_mem_copy_end() {
    let mut batch = xe2_batch();
    batch.copy(0, 1 << 40, 0xffff * 256 + 4096).unwrap();
    let pages = MEM_COPY | MEM_COPY_PAGE_MODE;
    let second = 0xffff * 256;
    assert_eq!(
        copies(batch),
        [
            (pages, [0xfffe, 0xfffe, 255], 0, 1 << 40),
            (pages, [15, 0, 4095], second, (1 << 40) + second),
        ]
    );

    let mut batch = xe2_batch();
    batch.copy(1, 2, 0x1_0000).unwrap();
    assert_eq!(
        copies(batch),
        [
            (MEM_COPY, [0xfffe, 0xfffe, 0], 1, 2),
            (MEM_COPY, [0, 0, 0], 0x1_0000, 0x1_0001),
        ],
        "addresses at different offsets in a page copy byte by byte"
    );
}
