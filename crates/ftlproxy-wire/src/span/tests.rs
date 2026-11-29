// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use alloc::vec::Vec;

#[test]
fn a_span_is_cut_at_every_multiple_of_the_step() {
    let pieces: Vec<_> = crate::span::cut_at_multiples(3..17, 5).collect();
    assert_eq!(pieces, [3..5, 5..10, 10..15, 15..17]);
    let aligned: Vec<_> = crate::span::cut_at_multiples(10..20, 5).collect();
    assert_eq!(aligned, [10..15, 15..20]);
}
