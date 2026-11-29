// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

#[cfg(doc)]
use super::Visitor;

/// How the callee of a [`Visitor::reported_out`] field counts its length, and checks the length
/// of a call against the length it reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// The bytes of one counted unit.
    pub unit: u32,
    /// Which lengths the callee accepts.
    pub fit: Fit,
}

/// The lengths that the callee of a [`Visitor::reported_out`] field accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// The reported length only.
    Exact,
    /// The reported length or a shorter one, of which it writes all.
    AtMost,
}

impl Report {
    /// A length in bytes.
    #[must_use]
    pub const fn bytes(fit: Fit) -> Report {
        Report { unit: 1, fit }
    }

    /// # Panics
    ///
    /// Never, since the size of `T` fits into 32 bits once the call compiles.
    #[must_use]
    pub fn elements<T>(fit: Fit) -> Report {
        const { assert!(size_of::<T>() <= u32::MAX as usize) };
        let unit = u32::try_from(size_of::<T>()).expect("the assert limits the size to 32 bits");
        Report { unit, fit }
    }

    /// The bytes of `len` units, unless they take more than 32 bits.
    #[must_use]
    pub fn bytes_of(self, len: u32) -> Option<u32> {
        len.checked_mul(self.unit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bytes_of_a_length_count_its_units_and_fail_past_32_bits() {
        let report = Report::elements::<u64>(Fit::AtMost);
        assert_eq!(
            (report.bytes_of(3), report.bytes_of(u32::MAX)),
            (Some(24), None)
        );
        assert_eq!(Report::bytes(Fit::Exact).bytes_of(u32::MAX), Some(u32::MAX));
    }
}
