// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Rust layouts of the Linux DRM uAPI header, and the description of an ioctl that every driver
//! shares.

#![no_std]
#![forbid(unsafe_code)]

use core::ffi::CStr;

/// Includes the generated source `$file` from the directory of `FTLPROXY_UAPI_SRC`. Each source
/// belongs in a module of its own, which separates the names of its headers from those of the
/// crate.
#[macro_export]
macro_rules! generated {
    ($file:literal) => {
        include!(concat!(
            env!(
                "FTLPROXY_UAPI_SRC",
                "FTLPROXY_UAPI_SRC must be the output of `nix-build nix -A uapi-src`; the dev shell sets it"
            ),
            "/",
            $file
        ));
    };
}

/// The layouts and constants of `drm/drm.h`, the layouts of the dumb buffer ioctls of
/// `drm/drm_mode.h`, and the `_IOC_*` constants of the ioctl encoding.
pub mod drm {
    generated!("drm.rs");

    /// `drm_timeout_abs_to_jiffies` in `drivers/gpu/drm/drm_syncobj.c` of Linux 7.2.11 turns this
    /// absolute `CLOCK_MONOTONIC` time into the longest wait of the scheduler, checked 2026-11-24.
    pub const SYNCOBJ_WAIT_NO_DEADLINE: i64 = i64::MAX;
}

/// The error numbers of `asm-generic/errno.h`, the clock ids of `linux/time.h`, and the length
/// and the identity register offsets of the standard configuration header of `linux/pci_regs.h`.
pub mod linux {
    generated!("linux.rs");
}

/// One ioctl of a DRM driver.
#[derive(Clone, Copy, Debug)]
pub struct Ioctl {
    /// The number of the ioctl. A driver ioctl sits at index `nr - DRM_COMMAND_BASE` of the
    /// driver's table.
    pub nr: u32,
    /// The command, which encodes the direction, the number and the argument size.
    pub cmd: u32,
    /// The name the DRM core gives the ioctl: the command macro without `DRM_IOCTL_`.
    pub name: &'static CStr,
}

impl Ioctl {
    /// The ioctl of a command, with the number taken from the command.
    #[must_use]
    pub const fn new(cmd: u32, name: &'static CStr) -> Self {
        Self {
            nr: ioc_nr(cmd),
            cmd,
            name,
        }
    }
}

/// Whether `table` is dense: its first entry is the ioctl `DRM_COMMAND_BASE`, and every next
/// entry is the next ioctl. The DRM core indexes the table of a driver by number, so a gap or a
/// swapped pair would register an ioctl under the number of another.
#[must_use]
pub const fn is_dense(table: &[Ioctl]) -> bool {
    let (mut index, mut nr) = (0, drm::DRM_COMMAND_BASE);
    while index < table.len() {
        if table[index].nr != nr {
            return false;
        }
        (index, nr) = (index + 1, nr + 1);
    }
    true
}

/// # Panics
///
/// Called at run time, panics if `table` is not dense.
pub const fn assert_dense_table(table: &[Ioctl]) {
    assert!(
        is_dense(table),
        "an ioctl table that is not dense from DRM_COMMAND_BASE"
    );
}

/// # Panics
///
/// Called at run time, panics if `value` does not fit into 16 bits.
#[must_use]
pub const fn narrow(value: u32) -> u16 {
    let [low, high, rest @ ..] = value.to_le_bytes();
    assert!(matches!(rest, [0, 0]), "a constant beyond 16 bits");
    u16::from_le_bytes([low, high])
}

/// # Panics
///
/// Called at run time, panics if `value` does not fit into 32 bits.
#[must_use]
pub const fn narrow_u32(value: u64) -> u32 {
    let [a, b, c, d, rest @ ..] = value.to_le_bytes();
    assert!(matches!(rest, [0, 0, 0, 0]), "a constant beyond 32 bits");
    u32::from_le_bytes([a, b, c, d])
}

/// `value`, a constant for a size or an index, which has 32 bits at least on every target. A value
/// beyond 32 bits fails to compile where a constant takes it, such as
/// `const { narrow_usize(VALUE) }`.
#[must_use]
pub const fn narrow_usize(value: u64) -> usize {
    narrow_u32(value) as usize
}

/// The number field of an ioctl command, as `_IOC_NR` reads it.
#[must_use]
pub const fn ioc_nr(cmd: u32) -> u32 {
    (cmd >> drm::_IOC_NRSHIFT) & drm::_IOC_NRMASK
}

/// The argument size field of an ioctl command, as `_IOC_SIZE` reads it.
#[must_use]
pub const fn ioc_size(cmd: u32) -> usize {
    ((cmd >> drm::_IOC_SIZESHIFT) & drm::_IOC_SIZEMASK) as usize
}

#[cfg(test)]
mod tests {
    use super::{
        Ioctl, assert_dense_table, drm::DRM_COMMAND_BASE, is_dense, narrow, narrow_u32,
        narrow_usize,
    };

    const fn ioctl_at(nr: u32) -> Ioctl {
        Ioctl {
            nr,
            cmd: 0,
            name: c"TEST",
        }
    }

    const DENSE: [Ioctl; 3] = [
        ioctl_at(DRM_COMMAND_BASE),
        ioctl_at(DRM_COMMAND_BASE + 1),
        ioctl_at(DRM_COMMAND_BASE + 2),
    ];

    const _: () = assert_dense_table(&DENSE);

    #[test]
    fn an_empty_table_is_dense() {
        assert_dense_table(&[]);
    }

    #[test]
    #[should_panic(expected = "not dense")]
    fn a_table_that_starts_after_the_command_base_is_not_dense() {
        assert_dense_table(&[ioctl_at(DRM_COMMAND_BASE + 1)]);
    }

    #[test]
    #[should_panic(expected = "not dense")]
    fn a_table_with_a_gap_is_not_dense() {
        assert_dense_table(&[ioctl_at(DRM_COMMAND_BASE), ioctl_at(DRM_COMMAND_BASE + 2)]);
    }

    #[test]
    #[should_panic(expected = "not dense")]
    fn a_table_with_a_swapped_pair_is_not_dense() {
        assert_dense_table(&[ioctl_at(DRM_COMMAND_BASE + 1), ioctl_at(DRM_COMMAND_BASE)]);
    }

    #[test]
    fn the_density_of_a_table_is_answered_without_a_panic() {
        assert!(is_dense(&DENSE));
        assert!(!is_dense(&[
            ioctl_at(DRM_COMMAND_BASE),
            ioctl_at(DRM_COMMAND_BASE + 2)
        ]));
        assert!(!is_dense(&[
            ioctl_at(DRM_COMMAND_BASE + 1),
            ioctl_at(DRM_COMMAND_BASE)
        ]));
    }

    #[test]
    fn a_constant_of_16_bits_narrows_to_itself() {
        assert_eq!(narrow(0), 0);
        assert_eq!(narrow(0x1234), 0x1234);
        assert_eq!(narrow(0xffff), u16::MAX);
    }

    #[test]
    #[should_panic(expected = "a constant beyond 16 bits")]
    fn a_constant_beyond_16_bits_does_not_narrow() {
        let _unreachable = narrow(0x1_0000);
    }

    #[test]
    fn a_constant_of_32_bits_narrows_to_itself() {
        assert_eq!(narrow_u32(0xffff_ffff), u32::MAX);
        assert_eq!(narrow_usize(0x1234_5678), 0x1234_5678);
    }

    #[test]
    #[should_panic(expected = "a constant beyond 32 bits")]
    fn a_constant_beyond_32_bits_does_not_narrow() {
        let _unreachable = narrow_u32(0x1_0000_0000);
    }
}
