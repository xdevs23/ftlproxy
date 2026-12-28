// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use crate::WireError;

/// The minor numbers of the host files of the character devices of a vendor, each at the index
/// that [`SessionFile::Character`] gives its host file, as a frame has them: a `u32` each.
///
/// [`SessionFile::Character`]: crate::SessionFile::Character
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CharacterMinors<B>(B);

impl<B: AsRef<[u8]>> CharacterMinors<B> {
    /// The minors that `bytes` holds.
    ///
    /// # Errors
    ///
    /// Fails with [`WireError::Malformed`] when `bytes` is not a whole number of minors.
    pub fn new(bytes: B) -> Result<Self, WireError> {
        match bytes.as_ref().as_chunks::<{ size_of::<u32>() }>() {
            (_, []) => Ok(CharacterMinors(bytes)),
            _ => Err(WireError::Malformed),
        }
    }

    /// The minors, in the order of the indices of the character devices.
    pub fn minors(&self) -> impl Iterator<Item = u32> {
        let (minors, _) = self.bytes().as_chunks::<{ size_of::<u32>() }>();
        minors.iter().copied().map(u32::from_ne_bytes)
    }

    /// The bytes of the minors as a frame has them.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.0.as_ref()
    }
}

#[cfg(any(test, feature = "alloc"))]
mod owned {
    use alloc::vec::Vec;

    use super::CharacterMinors;

    impl CharacterMinors<Vec<u8>> {
        /// The minors `minors`, at the index of each.
        pub fn from_minors(minors: impl IntoIterator<Item = u32>) -> Self {
            CharacterMinors(minors.into_iter().flat_map(u32::to_ne_bytes).collect())
        }
    }

    impl CharacterMinors<&mut [u8]> {
        #[must_use]
        pub fn into_owned(self) -> CharacterMinors<Vec<u8>> {
            CharacterMinors(self.0.to_vec())
        }
    }
}

#[cfg(test)]
mod tests;
