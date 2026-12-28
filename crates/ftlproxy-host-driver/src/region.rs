// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fmt;
use std::num::NonZeroU64;

use ftlproxy_wire::Errno;

/// The shared region size for a device with `vram_bytes` of VRAM: twice the next power of two, or
/// `None` when the device has no VRAM.
///
/// # Errors
///
/// Fails with [`RegionSizeError::Malformed`] when the size overflows `u64`.
pub fn region_size_for_vram(vram_bytes: u64) -> Result<Option<NonZeroU64>, RegionSizeError> {
    match vram_bytes {
        0 => Ok(None),
        total => total
            .checked_next_power_of_two()
            .and_then(|size| size.checked_mul(2))
            .map(NonZeroU64::new)
            .ok_or(RegionSizeError::Malformed),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSizeError {
    NoQuery(Errno),
    NotRun,
    Failed(Errno),
    Malformed,
    /// The driver lists the devices it drives without the device of the session.
    Unlisted,
}

impl fmt::Display for RegionSizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegionSizeError::NoQuery(errno) => {
                write!(f, "the driver fails the query of the memory: {errno:?}")
            }
            RegionSizeError::NotRun => f.write_str("the session could not run the query"),
            RegionSizeError::Failed(errno) => {
                write!(f, "the query of the memory failed: {errno:?}")
            }
            RegionSizeError::Malformed => f.write_str("the reply of the query does not parse"),
            RegionSizeError::Unlisted => {
                f.write_str("the driver lists its devices without the device of the session")
            }
        }
    }
}

impl Error for RegionSizeError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_region_size_doubles_next_power_of_two_of_vram() {
        assert_eq!(region_size_for_vram(0), Ok(None));
        assert_eq!(
            region_size_for_vram(12 << 30),
            Ok(NonZeroU64::new(32 << 30))
        );
        assert_eq!(
            region_size_for_vram(16 << 30),
            Ok(NonZeroU64::new(32 << 30))
        );
        assert_eq!(
            region_size_for_vram(u64::MAX),
            Err(RegionSizeError::Malformed)
        );
        assert_eq!(
            region_size_for_vram(1 << 63),
            Err(RegionSizeError::Malformed)
        );
    }
}
