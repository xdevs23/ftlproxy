// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use core::ops::{BitAnd, Not};

use super::{Feature, Visitor};

/// A word of flag bits, whose set bits a walk reports one by one.
pub trait FlagWord: Copy + Eq + BitAnd<Output = Self> + Not<Output = Self> {
    /// The word without set bits.
    const NONE: Self;

    /// The lowest set bit of the word alone, or [`FlagWord::NONE`] for a word without set bits.
    #[must_use]
    fn lowest_bit(self) -> Self;
}

impl FlagWord for u32 {
    const NONE: u32 = 0;

    fn lowest_bit(self) -> u32 {
        self.isolate_lowest_one()
    }
}

impl FlagWord for u64 {
    const NONE: u64 = 0;

    fn lowest_bit(self) -> u64 {
        self.isolate_lowest_one()
    }
}

/// Passes each set bit of `bits`, the lowest first, to [`Visitor::uses`] as the use `used` of it.
///
/// # Errors
///
/// Fails with the error that the visitor returns.
pub fn report_bits<V: Visitor, W: FlagWord, F: Feature>(
    v: &mut V,
    bits: W,
    used: fn(W) -> F,
) -> Result<(), V::Error> {
    let mut rest = bits;
    while rest != W::NONE {
        let bit = rest.lowest_bit();
        v.uses(used(bit))?;
        rest = rest & !bit;
    }
    Ok(())
}
