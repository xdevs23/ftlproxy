// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU16;

use super::*;

#[test]
fn mem_copy_fills_its_fields_as_xe_does() {
    let facts = MemCopyFacts { uncached_mocs: 3 };
    let mocs = (3 << 28) | (3 << 3);
    let pages = |pages| MemCopy::Pages {
        src: 0x1_0000_0100,
        dst: 0x200,
        pages: NonZeroU16::new(pages).unwrap(),
    };
    let page_mode = MEM_COPY | MEM_COPY_PAGE_MODE;
    let addresses = [0x100, 1, 0x200, 0];
    let fields = |head: [u32; 5]| [&head[..], &addresses, &[mocs]].concat();
    assert_eq!(
        pages(32).dwords(facts).to_vec(),
        fields([page_mode, 31, 1, 4095, 4095]),
        "whole pitches of 4096 bytes"
    );
    assert_eq!(
        pages(3).dwords(facts).to_vec(),
        fields([page_mode, 2, 2, 255, 255])
    );
    let bytes = MemCopy::Bytes {
        src: 0x1_0000_0100,
        dst: 0x200,
        len: NonZeroU16::new(5).unwrap(),
    };
    assert_eq!(bytes.dwords(facts).to_vec(), fields([MEM_COPY, 4, 4, 0, 0]));
}

#[test]
fn a_store_gives_the_address_low_half_first_and_then_the_value() {
    assert_eq!(
        store_data_imm(0x1_0000_0100, 0x5e1f_7e57),
        [MI_STORE_DATA_IMM, 0x100, 1, 0x5e1f_7e57]
    );
}
