// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

pub mod pci;
pub mod report;

use std::ffi::CStr;

use serde::Serialize;

pub const OPENCL_KERNEL: &str = include_str!("../kernels/complement.cl");

pub const OPENCL_KERNEL_FILE: &str = "crates/ftlproxy-compute/kernels/complement.cl";

pub const KERNEL_ENTRY: &CStr = c"complement";

pub const ELEMENTS: usize = 1 << 20;

pub const SEED: u32 = 0x5eed_c0de;

fn input(index: u32) -> u32 {
    index.wrapping_mul(0x9e37_79b1)
}

fn expected(index: u32) -> u32 {
    !input(index) ^ SEED
}

pub fn fill(values: &mut [u32]) {
    for (index, value) in (0..).zip(values) {
        *value = input(index);
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Checked<P, T> {
    pub items: usize,
    pub mismatches: usize,
    pub first_mismatch: Option<Mismatch<P, T>>,
}

pub trait Comparison {
    fn matched(&self) -> bool;
}

impl<P, T> Comparison for Checked<P, T> {
    fn matched(&self) -> bool {
        self.mismatches == 0
    }
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Mismatch<P, T> {
    pub position: P,
    pub expected: T,
    pub got: T,
}

#[must_use]
pub fn compare<P: Copy, T: PartialEq>(
    got: impl IntoIterator<Item = (P, T)>,
    expected: impl Fn(P) -> T,
) -> Checked<P, T> {
    let mut checked = Checked {
        items: 0,
        mismatches: 0,
        first_mismatch: None,
    };
    for (position, got) in got {
        checked.items += 1;
        let want = expected(position);
        if got != want {
            checked.mismatches += 1;
            if checked.first_mismatch.is_none() {
                checked.first_mismatch = Some(Mismatch {
                    position,
                    expected: want,
                    got,
                });
            }
        }
    }
    checked
}

#[must_use]
pub fn check(values: &[u32]) -> Checked<u32, u32> {
    compare((0..).zip(values.iter().copied()), expected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_check_counts_every_element_that_differs() {
        let mut values: Vec<u32> = (0..8).map(expected).collect();
        assert_eq!(
            check(&values),
            Checked {
                items: 8,
                mismatches: 0,
                first_mismatch: None
            }
        );
        values[3] = input(3);
        values[6] = 0;
        let checked = check(&values);
        assert_eq!(checked.mismatches, 2);
        assert!(!checked.matched());
        assert_eq!(
            checked.first_mismatch,
            Some(Mismatch {
                position: 3,
                expected: expected(3),
                got: input(3)
            })
        );
    }

    #[test]
    fn a_copy_that_never_happened_fails_the_check() {
        let unread: Vec<u32> = (0..64).map(|_| !0 ^ SEED).collect();
        assert_eq!(check(&unread).mismatches, 63);
        let mut unwritten = vec![0; 64];
        fill(&mut unwritten);
        assert_eq!(check(&unwritten).mismatches, 64);
    }
}
