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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

const MAX_COMMANDS: usize = (drm::DRM_COMMAND_END - drm::DRM_COMMAND_BASE) as usize;

/// Builds an indexed ioctl table from `entries`, placing each entry at index
/// `entry.nr - DRM_COMMAND_BASE` and leaving unused command numbers as `None`.
///
/// # Panics
///
/// Panics if `N` exceeds `DRM_COMMAND_END - DRM_COMMAND_BASE`, if any entry has a number below
/// `DRM_COMMAND_BASE`, at or above `DRM_COMMAND_END`, or beyond `DRM_COMMAND_BASE + N`, if two
/// entries share a number, or if the table has trailing empty slots.
#[must_use]
pub const fn index_ioctls<const N: usize>(entries: &[Ioctl]) -> [Option<Ioctl>; N] {
    assert!(
        N <= MAX_COMMANDS,
        "an ioctl table larger than the driver ioctl range"
    );
    let mut table = [None; N];
    let mut index = 0;
    while index < entries.len() {
        table = with_ioctl(table, entries[index]);
        index += 1;
    }
    assert!(
        N == 0 || table[N - 1].is_some(),
        "an ioctl table with trailing empty slots"
    );
    table
}

/// `table` with `ioctl` added at index `ioctl.nr - DRM_COMMAND_BASE`, such as an ioctl that the
/// header of its driver numbers but defines no command for.
///
/// # Panics
///
/// Panics if `ioctl` has a number below `DRM_COMMAND_BASE`, at or above `DRM_COMMAND_END`, or
/// beyond `DRM_COMMAND_BASE + N`, or if `table` has an ioctl with that number.
#[must_use]
pub const fn with_ioctl<const N: usize>(
    table: [Option<Ioctl>; N],
    ioctl: Ioctl,
) -> [Option<Ioctl>; N] {
    assert!(
        ioctl.nr >= drm::DRM_COMMAND_BASE,
        "an ioctl number below DRM_COMMAND_BASE"
    );
    assert!(
        ioctl.nr < drm::DRM_COMMAND_END,
        "an ioctl number at or above DRM_COMMAND_END"
    );
    let slot = (ioctl.nr - drm::DRM_COMMAND_BASE) as usize;
    assert!(slot < N, "an ioctl number beyond the end of the table");
    assert!(table[slot].is_none(), "two ioctls with the same number");
    let mut table = table;
    table[slot] = Some(ioctl);
    table
}

/// Whether `table` is indexed from `DRM_COMMAND_BASE`: its length is at most
/// `DRM_COMMAND_END - DRM_COMMAND_BASE`, and every `Some(ioctl)` at `index` has number
/// `DRM_COMMAND_BASE + index`. Unused numbers between ioctls are `None`.
#[must_use]
pub const fn is_indexed(table: &[Option<Ioctl>]) -> bool {
    if table.len() > MAX_COMMANDS {
        return false;
    }
    let (mut index, mut nr) = (0, drm::DRM_COMMAND_BASE);
    while index < table.len() {
        if matches!(table[index], Some(ioctl) if ioctl.nr != nr) {
            return false;
        }
        (index, nr) = (index + 1, nr + 1);
    }
    true
}

/// # Panics
///
/// Called at run time, panics if `table` is not indexed from `DRM_COMMAND_BASE`.
pub const fn assert_indexed_table(table: &[Option<Ioctl>]) {
    assert!(
        is_indexed(table),
        "an ioctl table that is not indexed from DRM_COMMAND_BASE"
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

/// Encodes an ioctl command, as Linux's `_IOC` macro does.
///
/// # Panics
///
/// Panics if `dir` exceeds `_IOC_DIRMASK`, `ty` exceeds `_IOC_TYPEMASK`, `nr` exceeds
/// `_IOC_NRMASK`, or `size` exceeds `_IOC_SIZEMASK`.
#[must_use]
pub const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> u32 {
    let ty = ty as u32;
    let nr = nr as u32;
    assert!(
        dir <= drm::_IOC_DIRMASK,
        "ioctl direction exceeds _IOC_DIRMASK"
    );
    assert!(ty <= drm::_IOC_TYPEMASK, "ioctl type exceeds _IOC_TYPEMASK");
    assert!(nr <= drm::_IOC_NRMASK, "ioctl number exceeds _IOC_NRMASK");
    assert!(
        size <= drm::_IOC_SIZEMASK as usize,
        "ioctl argument size exceeds _IOC_SIZEMASK"
    );
    let size = narrow_u32(size as u64);
    (dir << drm::_IOC_DIRSHIFT)
        | (ty << drm::_IOC_TYPESHIFT)
        | (nr << drm::_IOC_NRSHIFT)
        | (size << drm::_IOC_SIZESHIFT)
}

/// Encodes a write-only ioctl command (`_IOW`) for argument type `T`.
#[must_use]
pub const fn iow<T>(ty: u8, nr: u8) -> u32 {
    ioc(drm::_IOC_WRITE, ty, nr, size_of::<T>())
}

/// Encodes a read-write ioctl command (`_IOWR`) for argument type `T`.
#[must_use]
pub const fn iowr<T>(ty: u8, nr: u8) -> u32 {
    ioc(drm::_IOC_READ | drm::_IOC_WRITE, ty, nr, size_of::<T>())
}

/// The number field of an ioctl command, as `_IOC_NR` reads it.
#[must_use]
pub const fn ioc_nr(cmd: u32) -> u32 {
    (cmd >> drm::_IOC_NRSHIFT) & drm::_IOC_NRMASK
}

/// The type field of an ioctl command, as `_IOC_TYPE` reads it.
#[must_use]
pub const fn ioc_type(cmd: u32) -> u32 {
    (cmd >> drm::_IOC_TYPESHIFT) & drm::_IOC_TYPEMASK
}

/// The argument size field of an ioctl command, as `_IOC_SIZE` reads it.
#[must_use]
pub const fn ioc_size(cmd: u32) -> usize {
    ((cmd >> drm::_IOC_SIZESHIFT) & drm::_IOC_SIZEMASK) as usize
}

/// Whether the callee of an ioctl command writes the argument bytes back to the caller, as the
/// `_IOC_READ` bit of `_IOC_DIR` tells.
#[must_use]
pub const fn ioc_returns(cmd: u32) -> bool {
    (cmd >> drm::_IOC_DIRSHIFT) & drm::_IOC_DIRMASK & drm::_IOC_READ != 0
}

/// The command `cmd` with the argument size `size`, or `None` for a size above `_IOC_SIZEMASK`.
#[must_use]
pub fn ioc_resized(cmd: u32, size: usize) -> Option<u32> {
    let size = u32::try_from(size)
        .ok()
        .filter(|size| *size <= drm::_IOC_SIZEMASK)?;
    let field = drm::_IOC_SIZEMASK << drm::_IOC_SIZESHIFT;
    Some((cmd & !field) | (size << drm::_IOC_SIZESHIFT))
}

#[cfg(test)]
mod tests {
    use super::{
        Ioctl, MAX_COMMANDS, assert_indexed_table,
        drm::{DRM_COMMAND_BASE, DRM_COMMAND_END},
        index_ioctls, is_indexed, narrow, narrow_u32, narrow_usize, with_ioctl,
    };

    const fn ioctl_at(nr: u32) -> Ioctl {
        Ioctl {
            nr,
            cmd: 0,
            name: c"TEST",
        }
    }

    const SPARSE: [Option<Ioctl>; 4] = index_ioctls(&[
        ioctl_at(DRM_COMMAND_BASE + 3),
        ioctl_at(DRM_COMMAND_BASE),
        ioctl_at(DRM_COMMAND_BASE + 1),
    ]);

    const _: () = assert_indexed_table(&SPARSE);

    #[test]
    fn entries_with_holes_and_out_of_order_land_at_their_command_indices() {
        assert_eq!(
            SPARSE,
            [
                Some(ioctl_at(DRM_COMMAND_BASE)),
                Some(ioctl_at(DRM_COMMAND_BASE + 1)),
                None,
                Some(ioctl_at(DRM_COMMAND_BASE + 3)),
            ]
        );
        let empty: [Option<Ioctl>; 0] = index_ioctls(&[]);
        assert_eq!(empty, []);
        assert_indexed_table(&empty);
    }

    #[test]
    #[should_panic(expected = "below DRM_COMMAND_BASE")]
    fn an_ioctl_below_command_base_is_refused() {
        let table: [Option<Ioctl>; 1] = index_ioctls(&[ioctl_at(DRM_COMMAND_BASE - 1)]);
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "at or above DRM_COMMAND_END")]
    fn an_ioctl_at_command_end_is_refused() {
        let table: [Option<Ioctl>; 1] = index_ioctls(&[ioctl_at(DRM_COMMAND_END)]);
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "beyond the end of the table")]
    fn an_ioctl_beyond_the_table_length_is_refused() {
        let table: [Option<Ioctl>; 2] = index_ioctls(&[ioctl_at(DRM_COMMAND_BASE + 2)]);
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "same number")]
    fn two_ioctls_with_the_same_number_are_refused() {
        let table: [Option<Ioctl>; 1] =
            index_ioctls(&[ioctl_at(DRM_COMMAND_BASE), ioctl_at(DRM_COMMAND_BASE)]);
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "trailing empty slots")]
    fn trailing_empty_slots_are_refused() {
        let table: [Option<Ioctl>; 3] = index_ioctls(&[ioctl_at(DRM_COMMAND_BASE)]);
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "larger than the driver ioctl range")]
    fn a_table_larger_than_the_driver_range_is_refused() {
        let table: [Option<Ioctl>; MAX_COMMANDS + 1] = index_ioctls(&[]);
        panic!("expected panic, got {table:?}");
    }

    #[test]
    fn an_added_ioctl_takes_its_empty_slot_and_leaves_the_others() {
        let added = with_ioctl(SPARSE, ioctl_at(DRM_COMMAND_BASE + 2));
        assert_eq!(
            added,
            [
                Some(ioctl_at(DRM_COMMAND_BASE)),
                Some(ioctl_at(DRM_COMMAND_BASE + 1)),
                Some(ioctl_at(DRM_COMMAND_BASE + 2)),
                Some(ioctl_at(DRM_COMMAND_BASE + 3)),
            ]
        );
        assert_indexed_table(&added);
    }

    #[test]
    #[should_panic(expected = "same number")]
    fn an_added_ioctl_with_the_number_of_a_listed_one_is_refused() {
        let table = with_ioctl(SPARSE, ioctl_at(DRM_COMMAND_BASE + 1));
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "beyond the end of the table")]
    fn an_added_ioctl_beyond_the_table_length_is_refused() {
        let table = with_ioctl(SPARSE, ioctl_at(DRM_COMMAND_BASE + 4));
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "below DRM_COMMAND_BASE")]
    fn an_added_ioctl_below_command_base_is_refused() {
        let table = with_ioctl(SPARSE, ioctl_at(DRM_COMMAND_BASE - 1));
        panic!("expected panic, got {table:?}");
    }

    #[test]
    #[should_panic(expected = "not indexed")]
    fn a_table_with_a_misplaced_entry_is_not_indexed() {
        assert_indexed_table(&[Some(ioctl_at(DRM_COMMAND_BASE + 1))]);
    }

    #[test]
    #[should_panic(expected = "not indexed")]
    fn a_table_with_a_swapped_pair_is_not_indexed() {
        assert_indexed_table(&[
            Some(ioctl_at(DRM_COMMAND_BASE + 1)),
            Some(ioctl_at(DRM_COMMAND_BASE)),
        ]);
    }

    #[test]
    fn indexing_of_a_table_is_answered_without_a_panic() {
        assert!(is_indexed(&[]));
        assert!(is_indexed(&SPARSE));
        assert!(is_indexed(&[None, Some(ioctl_at(DRM_COMMAND_BASE + 1))]));
        assert!(!is_indexed(&[
            Some(ioctl_at(DRM_COMMAND_BASE)),
            Some(ioctl_at(DRM_COMMAND_BASE + 2)),
        ]));
        assert!(!is_indexed(&[None; MAX_COMMANDS + 1]));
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
        let narrowed = narrow(0x1_0000);
        panic!("expected panic, got {narrowed}");
    }

    #[test]
    fn a_constant_of_32_bits_narrows_to_itself() {
        assert_eq!(narrow_u32(0xffff_ffff), u32::MAX);
        assert_eq!(narrow_usize(0x1234_5678), 0x1234_5678);
    }

    #[test]
    #[should_panic(expected = "a constant beyond 32 bits")]
    fn a_constant_beyond_32_bits_does_not_narrow() {
        let narrowed = narrow_u32(0x1_0000_0000);
        panic!("expected panic, got {narrowed}");
    }

    #[test]
    fn ioc_helpers_match_linux_drm_commands() {
        use super::{drm, ioc_nr, ioc_size, iow, iowr};

        let prime = iowr::<drm::DrmPrimeHandle>(b'd', 0x2d);
        assert_eq!(prime, drm::DRM_IOCTL_PRIME_HANDLE_TO_FD);
        assert_eq!(ioc_nr(prime), 0x2d);
        assert_eq!(ioc_size(prime), size_of::<drm::DrmPrimeHandle>());

        let create = iowr::<drm::DrmSyncobjCreate>(b'd', 0xbf);
        assert_eq!(create, drm::DRM_IOCTL_SYNCOBJ_CREATE);

        let gem_close = iow::<drm::DrmGemClose>(b'd', 0x09);
        assert_eq!(gem_close, drm::DRM_IOCTL_GEM_CLOSE);
    }

    #[test]
    fn only_a_command_that_reads_the_argument_bytes_returns_them() {
        use super::{drm, ioc_returns};

        assert!(ioc_returns(drm::DRM_IOCTL_PRIME_HANDLE_TO_FD));
        assert!(!ioc_returns(drm::DRM_IOCTL_GEM_CLOSE));
    }

    #[test]
    fn ioc_resized_changes_only_the_size_field_and_returns_none_above_ioc_sizemask() {
        use super::{drm, ioc_resized, ioc_size, iowr};

        let prime = iowr::<drm::DrmPrimeHandle>(b'd', 0x2d);
        let size_field = drm::_IOC_SIZEMASK << drm::_IOC_SIZESHIFT;
        let largest_size = drm::_IOC_SIZEMASK as usize;
        for size in [0, 100, largest_size] {
            let resized = ioc_resized(prime, size);
            assert_eq!(resized.map(ioc_size), Some(size));
            assert_eq!(
                resized.map(|cmd| cmd & !size_field),
                Some(prime & !size_field)
            );
        }
        assert_eq!(ioc_resized(prime, largest_size + 1), None);
    }
}
